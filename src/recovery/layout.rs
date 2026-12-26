//! Journal migration layout: a directory barrier holding the migrated record.
//!
//! A version-1 journal written by an older build is a regular `.json` file at
//! its original path. Changing only its schema version in place is not enough:
//! an older recovery that already loaded the record can still write a version-1
//! file over that path and start cleanup beside the new claim. The migration
//! boundary therefore replaces the original path with a directory and stores
//! the migrated record inside it as `record.json`. Renaming a regular file over
//! a directory fails, so an older recovery's restore cannot undo the boundary;
//! older journal listings skip directories, and older readers cannot open the
//! directory as a journal file.

use std::{io, io::Write as _};

use camino::{Utf8Path, Utf8PathBuf};
#[cfg(unix)]
use cap_std::fs_utf8::OpenOptionsExt as _;
use cap_std::{
    ambient_authority,
    fs_utf8::{Dir, OpenOptions},
};

use super::migration::{backup_name, retire_backup, retire_for_journal, staging_name};

/// File name holding the migrated record inside its barrier directory.
const RECORD_FILE_NAME: &str = "record.json";
/// Permission bits for a migrated record, matching a new journal file.
#[cfg(unix)]
const RECORD_MODE: u32 = 0o600;

/// Returns the path that actually holds the record for `path`.
///
/// A directory at `path` containing `record.json` is a migration barrier: the
/// record lives in that inner file. Every other path is returned unchanged,
/// including a missing path or an ordinary directory, so a plain directory
/// still fails to load as before.
#[must_use]
pub(super) fn record_path(path: &Utf8Path) -> Utf8PathBuf {
    if is_migrated_barrier(path) {
        path.join(RECORD_FILE_NAME)
    } else {
        path.to_path_buf()
    }
}

/// Reports whether `path` is a migration barrier directory with its record.
#[must_use]
pub(super) fn is_migrated_barrier(path: &Utf8Path) -> bool {
    let (Some(parent), Some(name)) = (path.parent(), path.file_name()) else {
        return false;
    };
    let Ok(dir) = Dir::open_ambient_dir(parent, ambient_authority()) else {
        return false;
    };
    is_barrier_directory(&dir, name)
}

/// Reports whether `name` inside `dir` is a barrier directory with its record.
///
/// The check opens only the named directory inside the capability, so callers
/// holding a directory handle can classify staging and backup artefacts
/// without rebuilding an ambient path.
pub(super) fn is_barrier_directory(dir: &Dir, name: &str) -> bool {
    dir.symlink_metadata(name).is_ok_and(|meta| meta.is_dir())
        && dir
            .open_dir(name)
            .and_then(|inner| inner.symlink_metadata(RECORD_FILE_NAME))
            .is_ok_and(|meta| meta.is_file())
}

/// Writes `contents` into a new staging directory as a migrated record.
///
/// Returns the staging directory's name inside the journal's directory. The
/// record is synced before the directory is synced, so a published barrier
/// always contains a complete file. The staging directory is created private
/// on Unix, matching the record it contains.
pub(super) fn stage_migrated_record(
    dir: &Dir,
    journal_path: &Utf8Path,
    contents: &str,
) -> io::Result<String> {
    let journal_name = file_name(journal_path).map_err(io::Error::other)?;
    let parent = parent_of(journal_path);
    let staging = staging_name(journal_name);
    let staging_path = parent.join(&staging);
    create_private_dir(dir, &staging)?;
    if let Err(error) = write_staged_record(dir, &staging, contents) {
        drop(dir.remove_dir_all(&staging));
        return Err(io::Error::other(format!(
            "the migration staging directory {staging_path} could not be written: {error}"
        )));
    }
    if let Err(error) = sync_dir(&dir.open_dir(&staging)?) {
        drop(dir.remove_dir_all(&staging));
        return Err(error);
    }
    Ok(staging)
}

/// Creates a private staging directory on Unix, or an ordinary one elsewhere.
fn create_private_dir(dir: &Dir, name: &str) -> io::Result<()> {
    #[cfg(unix)]
    {
        use cap_std::fs::DirBuilderExt as _;

        let mut builder = cap_std::fs::DirBuilder::new();
        builder.mode(0o700);
        dir.create_dir_with(name, &builder)
    }
    #[cfg(not(unix))]
    dir.create_dir(name)
}

/// Writes `record.json` with private permissions inside a staging directory.
fn write_staged_record(dir: &Dir, staging: &str, contents: &str) -> io::Result<()> {
    let inner = dir.open_dir(staging)?;
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    options.mode(RECORD_MODE);
    let mut file = inner.open_with(RECORD_FILE_NAME, &options)?;
    file.write_all(contents.as_bytes())?;
    file.sync_all()
}

/// Publishes a staged migrated record at the journal's logical path.
///
/// On platforms with an atomic rename exchange the barrier directory and the
/// original file are swapped in one operation, so the original path is never
/// absent. Other platforms rename the original aside, move the staging
/// directory into place, and remove the displaced original; a concurrent older
/// writer there is excluded by the documented operator quiescence procedure.
pub(super) fn publish_barrier(dir: &Dir, journal_path: &Utf8Path, staging: &str) -> io::Result<()> {
    let journal_name = file_name(journal_path).map_err(io::Error::other)?;
    match exchange_staged(dir, journal_name, staging) {
        Ok(true) => {
            // The staging name now holds the displaced version-1 file, which
            // is no longer authoritative.
            drop(dir.remove_file(staging));
            sync_dir(dir)
        }
        Ok(false) => fallback_publish(dir, journal_path, staging),
        Err(error) => {
            drop(dir.remove_dir_all(staging));
            Err(error)
        }
    }
}

/// Swaps the staged directory and `journal_name` atomically when supported.
///
/// Returns `Ok(false)` when this platform has no atomic exchange primitive, so
/// the caller can take the portable path. The call is performed through
/// capability handles, keeping every path inside the journal directory.
#[cfg(any(
    target_os = "linux",
    target_os = "android",
    target_os = "macos",
    target_os = "ios",
    target_os = "tvos",
    target_os = "watchos",
    target_os = "visionos"
))]
fn exchange_staged(dir: &Dir, journal_name: &str, staging: &str) -> io::Result<bool> {
    use std::os::fd::AsFd as _;

    match rustix::fs::renameat_with(
        dir.as_fd(),
        staging,
        dir.as_fd(),
        journal_name,
        rustix::fs::RenameFlags::EXCHANGE,
    ) {
        Ok(()) => Ok(true),
        // Some filesystems, including several FUSE mounts, reject an atomic
        // exchange even though the platform syscall exists. Fall back to the
        // portable publication, whose operator quiescence guarantee is
        // documented, rather than refusing to migrate.
        Err(rustix::io::Errno::INVAL | rustix::io::Errno::NOSYS) => Ok(false),
        // `EOPNOTSUPP` and `ENOTSUP` are the same value on Linux, so match the
        // canonical spelling there to avoid an unreachable pattern.
        #[cfg(target_os = "linux")]
        Err(rustix::io::Errno::OPNOTSUPP) => Ok(false),
        #[cfg(not(target_os = "linux"))]
        Err(rustix::io::Errno::NOTSUP) => Ok(false),
        Err(error) => Err(io::Error::from(error)),
    }
}

/// Reports that this platform lacks atomic exchange support.
#[cfg(not(any(
    target_os = "linux",
    target_os = "android",
    target_os = "macos",
    target_os = "ios",
    target_os = "tvos",
    target_os = "watchos",
    target_os = "visionos"
)))]
fn exchange_staged(_dir: &Dir, _journal_name: &str, _staging: &str) -> io::Result<bool> {
    Ok(false)
}

/// Portable publication for platforms without rename exchange.
fn fallback_publish(dir: &Dir, journal_path: &Utf8Path, staging: &str) -> io::Result<()> {
    let backup = fallback_begin(dir, journal_path)?;
    fallback_complete(dir, journal_path, staging, &backup)
}

/// Renames the original journal aside, the first step of fallback publication.
///
/// Returns the hidden backup name. A process interrupted after this rename
/// leaves the logical path absent with both the backup and the staged barrier
/// present; journal listing recognizes those artefacts and the next claim
/// repairs them before replay starts.
pub(super) fn fallback_begin(dir: &Dir, journal_path: &Utf8Path) -> io::Result<String> {
    let journal_name = file_name(journal_path).map_err(io::Error::other)?;
    let backup = backup_name(journal_name);
    dir.rename(journal_name, dir, backup.as_str())?;
    Ok(backup)
}

/// Moves the staged barrier into place and removes the displaced backup.
pub(super) fn fallback_complete(
    dir: &Dir,
    journal_path: &Utf8Path,
    staging: &str,
    backup: &str,
) -> io::Result<()> {
    let journal_name = file_name(journal_path).map_err(io::Error::other)?;
    match dir.rename(staging, dir, journal_name) {
        Ok(()) => {
            retire_backup(dir, journal_name, backup)?;
            sync_dir(dir)
        }
        Err(error) => {
            if dir.metadata(journal_name).is_err() {
                drop(dir.rename(backup, dir, journal_name));
            }
            drop(dir.remove_dir_all(staging));
            Err(io::Error::other(format!(
                "the migration barrier for {journal_path} could not be published: {error}"
            )))
        }
    }
}

/// Writes `contents` to a migrated record that already sits behind a barrier.
///
/// The barrier directory already blocks an older recovery's rename, so the
/// inner record is replaced atomically through the regular journal writer.
pub(super) fn rewrite_migrated_record(
    path: &Utf8Path,
    contents: &str,
) -> Result<(), super::JournalError> {
    super::atomic::write_atomic(&path.join(RECORD_FILE_NAME), contents)
}

/// Removes the record for logical `path`, including a migration barrier
/// directory when one is present.
///
/// A missing record or barrier is already removed. Removing a migrated record
/// leaves its directory in place only when the directory cannot be removed,
/// which is reported rather than hidden.
pub(super) fn remove_record(path: &Utf8Path) -> Result<(), super::JournalError> {
    let migrated = is_migrated_barrier(path);
    let record = if migrated {
        path.join(RECORD_FILE_NAME)
    } else {
        path.to_path_buf()
    };
    retire_obsolete_artefacts(path)?;
    remove_file_if_present(&record)?;
    if migrated {
        remove_dir_if_present(path)?;
        sync_parent(path)?;
    }
    Ok(())
}

/// Retires leftover fallback artefacts before the logical journal is removed.
///
/// A discoverable backup would otherwise be listed as this journal after its
/// record is gone, and the next claim could restore the old record. A missing
/// parent directory has no artefacts to retire.
fn retire_obsolete_artefacts(path: &Utf8Path) -> Result<(), super::JournalError> {
    let Some(dir) = open_parent_if_present(path)? else {
        return Ok(());
    };
    let name = file_name(path)?;
    retire_for_journal(&dir, name).map_err(|error| super::JournalError::io(path, &error))
}

/// Removes one file, treating absence as success.
pub(super) fn remove_file_if_present(path: &Utf8Path) -> Result<(), super::JournalError> {
    remove_entry_if_present(path, EntryKind::File)
}

/// Removes one barrier directory, treating absence as success.
fn remove_dir_if_present(path: &Utf8Path) -> Result<(), super::JournalError> {
    remove_entry_if_present(path, EntryKind::Dir)
}

/// Which directory entry kind `remove_entry_if_present` removes.
#[derive(Clone, Copy)]
enum EntryKind {
    /// A regular file or symlink.
    File,
    /// An empty directory.
    Dir,
}

/// Removes `path` with `kind`, treating absence as success.
fn remove_entry_if_present(path: &Utf8Path, kind: EntryKind) -> Result<(), super::JournalError> {
    let Some(dir) = open_parent_if_present(path)? else {
        return Ok(());
    };
    let name = file_name(path)?;
    let result = match kind {
        EntryKind::File => dir.remove_file(name),
        EntryKind::Dir => dir.remove_dir(name),
    };
    match result {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(super::JournalError::io(path, &error)),
    }
}

/// Syncs the parent directory of `path` after a structural change.
fn sync_parent(path: &Utf8Path) -> Result<(), super::JournalError> {
    let Some(dir) = open_parent_if_present(path)? else {
        return Ok(());
    };
    sync_dir(&dir).map_err(|error| {
        let parent = path.parent().unwrap_or_else(|| Utf8Path::new("."));
        super::JournalError::io(parent, &error)
    })
}

/// Syncs a directory so its entries survive a crash.
pub(super) fn sync_dir(dir: &Dir) -> io::Result<()> {
    dir.open(".").and_then(|handle| handle.sync_all())
}

/// Opens the parent directory of `path`, or reports `None` when absent.
fn open_parent_if_present(path: &Utf8Path) -> Result<Option<Dir>, super::JournalError> {
    let parent = path
        .parent()
        .filter(|parent| !parent.as_str().is_empty())
        .unwrap_or_else(|| Utf8Path::new("."));
    match Dir::open_ambient_dir(parent, ambient_authority()) {
        Ok(dir) => Ok(Some(dir)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(super::JournalError::io(parent, &error)),
    }
}

/// Returns the parent directory of `path`, using the current directory when
/// the path has none or names a bare file.
fn parent_of(path: &Utf8Path) -> &Utf8Path {
    path.parent()
        .filter(|parent| !parent.as_str().is_empty())
        .unwrap_or_else(|| Utf8Path::new("."))
}

/// Returns the file name of `path`.
pub(super) fn file_name(path: &Utf8Path) -> Result<&str, super::JournalError> {
    path.file_name().ok_or_else(|| super::JournalError::Io {
        path: path.to_path_buf(),
        message: String::from("journal path has no file name"),
    })
}
