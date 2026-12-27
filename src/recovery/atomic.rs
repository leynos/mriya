//! Atomic journal file replacement.
//!
//! Journals are written to a same-directory temporary file and renamed over
//! the destination, so an interrupted write leaves either the previous
//! snapshot or the new one.

use std::io::Write;

use camino::Utf8Path;
#[cfg(unix)]
use cap_std::fs_utf8::OpenOptionsExt as _;
use cap_std::{
    ambient_authority,
    fs_utf8::{Dir, OpenOptions},
};

use super::{JournalError, store::file_name};

/// Writes `contents` to a same-directory temporary file, then renames it over
/// `path`.
///
/// The temporary file is created with mode `0600` so the journal, which names
/// billable resources, is never readable by other users, even briefly.
pub(in crate::recovery) fn write_atomic(
    path: &Utf8Path,
    contents: &str,
) -> Result<(), JournalError> {
    let parent = path
        .parent()
        .filter(|parent| !parent.as_str().is_empty())
        .unwrap_or_else(|| Utf8Path::new("."));
    let name = file_name(path)?;

    Dir::create_ambient_dir_all(parent, ambient_authority())
        .map_err(|err| JournalError::io(parent, &err))?;
    let dir = Dir::open_ambient_dir(parent, ambient_authority())
        .map_err(|err| JournalError::io(parent, &err))?;

    // A fresh staging name per write: a stale file from an interrupted write
    // may be group- or world-readable, and reopening it would keep that mode
    // while the journal contents are written.
    let temporary = format!(".{name}.{staging}.tmp", staging = uuid::Uuid::new_v4());
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    options.mode(0o600);

    let mut file = dir
        .open_with(&temporary, &options)
        .map_err(|err| JournalError::io(path, &err))?;
    file.write_all(contents.as_bytes())
        .map_err(|err| JournalError::io(path, &err))?;
    file.sync_all()
        .map_err(|err| JournalError::io(path, &err))?;
    drop(file);

    dir.rename(&temporary, &dir, name)
        .map_err(|err| JournalError::io(path, &err))?;
    // The rename is only durable once the directory entry is on disk; a
    // crash could otherwise restore an older snapshot after the write was
    // acknowledged.
    dir.open(".")
        .and_then(|handle| handle.sync_all())
        .map_err(|err| JournalError::io(parent, &err))
}
