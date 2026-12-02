//! Platforms tempfile has no specific code for: what `std::fs` alone can do.
//!
//! Where std has no filesystem either (`wasm32-unknown-unknown`, say), its calls answer
//! `Unsupported` themselves, so this is never worse than refusing outright.

use std::ffi::OsStr;
use std::fs::{self, File, OpenOptions};
use std::io;
use std::path::Path;

use crate::util;

fn not_supported<T>(msg: &str) -> io::Result<T> {
    Err(io::Error::new(io::ErrorKind::Unsupported, msg))
}

pub fn create_named(
    path: &Path,
    open_options: &mut OpenOptions,
    permissions: Option<&std::fs::Permissions>,
) -> io::Result<File> {
    // As on Windows: std can only make a file read-only, and one made so could not be written.
    if permissions.map_or(false, |p| p.readonly()) {
        return not_supported("changing permissions is not supported on this platform");
    }
    open_options
        .read(true)
        .write(true)
        .create_new(true)
        .open(path)
}

pub fn create(dir: &Path) -> io::Result<File> {
    util::create_helper(
        dir,
        OsStr::new(".tmp"),
        OsStr::new(""),
        crate::NUM_RAND_CHARS,
        |path| {
            let file = OpenOptions::new()
                .read(true)
                .write(true)
                .create_new(true)
                .open(&path)?;
            // An unnamed file is a named one deleted while it is open. Some systems refuse to
            // delete an open file: the file is closed and deleted, and there is no unnamed one.
            match fs::remove_file(&path) {
                Ok(()) => Ok(file),
                Err(_) => {
                    drop(file);
                    let _ = fs::remove_file(&path);
                    not_supported("an open file cannot be deleted on this platform, so unnamed temporary files are not supported")
                }
            }
        },
    )
}

pub fn reopen(_file: &File, _path: &Path) -> io::Result<File> {
    // Opening the path again could open another file put in its place; std has no way to tell.
    not_supported("securely reopening a file is not supported on this platform")
}

pub fn persist(old_path: &Path, new_path: &Path, overwrite: bool) -> io::Result<()> {
    if overwrite {
        fs::rename(old_path, new_path)
    } else {
        // A hard link fails if the new name exists; then the old name goes. Where there are no
        // hard links this fails too, rather than risk overwriting a file made in the meantime.
        fs::hard_link(old_path, new_path)?;
        let _ = fs::remove_file(old_path);
        Ok(())
    }
}

pub fn keep(_path: &Path) -> io::Result<()> {
    Ok(())
}
