use std::ffi::OsStr;
use std::fs::{File, OpenOptions};
use std::os::windows::ffi::OsStrExt;
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::{AsRawHandle, FromRawHandle, RawHandle};
use std::path::Path;
use std::{io, iter};

use windows_sys::Win32::Foundation::{
    ERROR_INVALID_FUNCTION, ERROR_INVALID_PARAMETER, ERROR_NOT_SUPPORTED, HANDLE,
    INVALID_HANDLE_VALUE,
};
use windows_sys::Win32::Storage::FileSystem::{
    FileRenameInfoEx, GetFullPathNameW, MoveFileExW, ReOpenFile, SetFileAttributesW,
    SetFileInformationByHandle, DELETE, FILE_ATTRIBUTE_NORMAL, FILE_ATTRIBUTE_TEMPORARY,
    FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_DELETE_ON_CLOSE, FILE_FLAG_OPEN_REPARSE_POINT,
    FILE_GENERIC_READ, FILE_GENERIC_WRITE, FILE_RENAME_INFO, FILE_SHARE_DELETE, FILE_SHARE_READ,
    FILE_SHARE_WRITE, MOVEFILE_REPLACE_EXISTING,
};

use crate::util;

fn to_utf16(s: &Path) -> Vec<u16> {
    s.as_os_str().encode_wide().chain(iter::once(0)).collect()
}

fn not_supported<T>(msg: &str) -> io::Result<T> {
    Err(io::Error::new(io::ErrorKind::Other, msg))
}

pub fn create_named(
    path: &Path,
    open_options: &mut OpenOptions,
    permissions: Option<&std::fs::Permissions>,
) -> io::Result<File> {
    if permissions.map_or(false, |p| p.readonly()) {
        return not_supported("changing permissions is not supported on this platform");
    }
    open_options
        .create_new(true)
        .read(true)
        .write(true)
        .custom_flags(FILE_ATTRIBUTE_TEMPORARY)
        .open(path)
}

pub fn create(dir: &Path) -> io::Result<File> {
    util::create_helper(
        dir,
        OsStr::new(".tmp"),
        OsStr::new(""),
        crate::NUM_RAND_CHARS,
        |path| {
            let f = OpenOptions::new()
                .create_new(true)
                .read(true)
                .write(true)
                .share_mode(0)
                .custom_flags(FILE_ATTRIBUTE_TEMPORARY | FILE_FLAG_DELETE_ON_CLOSE)
                .open(path)?;
            // NOTE: in theory, we could delete the file immediately (we open the file in "unix
            // semantics" mode) but this seemed to corrupt something in Windows at scale (see #339).
            // So we just rely on `FILE_FLAG_DELETE_ON_CLOSE`.
            Ok(f)
        },
    )
}

pub fn reopen(file: &File, _path: &Path) -> io::Result<File> {
    let handle = file.as_raw_handle();
    unsafe {
        let handle = ReOpenFile(
            handle as HANDLE,
            FILE_GENERIC_READ | FILE_GENERIC_WRITE,
            FILE_SHARE_DELETE | FILE_SHARE_READ | FILE_SHARE_WRITE,
            0,
        );
        if handle == INVALID_HANDLE_VALUE {
            Err(io::Error::last_os_error())
        } else {
            Ok(FromRawHandle::from_raw_handle(handle as RawHandle))
        }
    }
}

pub fn keep(path: &Path) -> io::Result<()> {
    unsafe {
        let path_w = to_utf16(path);
        if SetFileAttributesW(path_w.as_ptr(), FILE_ATTRIBUTE_NORMAL) == 0 {
            Err(io::Error::last_os_error())
        } else {
            Ok(())
        }
    }
}

const FILE_RENAME_FLAG_REPLACE_IF_EXISTS: u32 = 0x0000_0001;
const FILE_RENAME_FLAG_POSIX_SEMANTICS: u32 = 0x0000_0002;

unsafe fn full_path_w(path_w: &[u16]) -> io::Result<Vec<u16>> {
    let mut cap = 260usize;
    loop {
        let mut buf = vec![0u16; cap];
        let len = GetFullPathNameW(
            path_w.as_ptr(),
            cap as u32,
            buf.as_mut_ptr(),
            std::ptr::null_mut(),
        );
        if len == 0 {
            return Err(io::Error::last_os_error());
        }
        let len = len as usize;
        if len < cap {
            buf.truncate(len);
            return Ok(buf);
        }
        cap = len;
    }
}

unsafe fn posix_replace(old_path: &Path, new_path_w: &[u16]) -> io::Result<()> {
    let full_new_w = full_path_w(new_path_w)?;
    let name_bytes = full_new_w
        .len()
        .checked_mul(std::mem::size_of::<u16>())
        .and_then(|n| u32::try_from(n).ok())
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "destination path too long"))?;

    let file = OpenOptions::new()
        .access_mode(DELETE)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_BACKUP_SEMANTICS)
        .open(old_path)?;
    let sample = FILE_RENAME_INFO::default();
    let header_len = std::ptr::addr_of!(sample.FileName) as usize - (&sample as *const _ as usize);
    let total_bytes = header_len + name_bytes as usize;
    let alloc_bytes =
        (total_bytes + std::mem::size_of::<u16>()).max(std::mem::size_of::<FILE_RENAME_INFO>());
    let mut buf = vec![0u64; (alloc_bytes + 7) / 8];
    let info = buf.as_mut_ptr() as *mut FILE_RENAME_INFO;
    (*info).Anonymous.Flags = FILE_RENAME_FLAG_REPLACE_IF_EXISTS | FILE_RENAME_FLAG_POSIX_SEMANTICS;
    (*info).FileNameLength = name_bytes;
    std::ptr::copy_nonoverlapping(
        full_new_w.as_ptr(),
        std::ptr::addr_of_mut!((*info).FileName) as *mut u16,
        full_new_w.len(),
    );

    if SetFileInformationByHandle(
        file.as_raw_handle() as HANDLE,
        FileRenameInfoEx,
        buf.as_ptr() as *const _,
        total_bytes as u32,
    ) == 0
    {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

pub fn persist(old_path: &Path, new_path: &Path, overwrite: bool) -> io::Result<()> {
    unsafe {
        let old_path_w = to_utf16(old_path);
        let new_path_w = to_utf16(new_path);

        // Don't succeed if this fails. We don't want to claim to have successfully persisted a file
        // still marked as temporary because this file won't have the same consistency guarantees.
        if SetFileAttributesW(old_path_w.as_ptr(), FILE_ATTRIBUTE_NORMAL) == 0 {
            return Err(io::Error::last_os_error());
        }

        let res = if overwrite {
            match posix_replace(old_path, &new_path_w) {
                Ok(()) => Ok(()),
                Err(e)
                    if matches!(
                        e.raw_os_error().map(|c| c as u32),
                        Some(
                            ERROR_INVALID_PARAMETER | ERROR_NOT_SUPPORTED | ERROR_INVALID_FUNCTION
                        )
                    ) =>
                {
                    if MoveFileExW(
                        old_path_w.as_ptr(),
                        new_path_w.as_ptr(),
                        MOVEFILE_REPLACE_EXISTING,
                    ) == 0
                    {
                        Err(io::Error::last_os_error())
                    } else {
                        Ok(())
                    }
                }
                Err(e) => Err(e),
            }
        } else if MoveFileExW(old_path_w.as_ptr(), new_path_w.as_ptr(), 0) == 0 {
            Err(io::Error::last_os_error())
        } else {
            Ok(())
        };

        if let Err(e) = res {
            // If this fails, the temporary file is now un-hidden and no longer marked temporary
            // (slightly less efficient) but it will still work.
            let _ = SetFileAttributesW(old_path_w.as_ptr(), FILE_ATTRIBUTE_TEMPORARY);
            Err(e)
        } else {
            Ok(())
        }
    }
}
