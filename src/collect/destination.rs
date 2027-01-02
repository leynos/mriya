//! Resolution, creation and canonicalization of the local collection
//! destination.
//!
//! The destination is created when absent and must be empty when present. Its
//! canonical absolute path is stored on the request so a local operand that
//! contains `:` is never read as a remote rsync operand. Canonicalization is
//! ambient-aware so an absolute symlink in the user-selected destination or
//! one of its ancestors resolves to its target; capability handles are opened
//! below the resolved path afterwards.

use camino::{Utf8Path, Utf8PathBuf};
use cap_std::{ambient_authority, fs_utf8::Dir};

use super::CollectSpecError;

/// Resolves, creates and validates the destination, returning its canonical
/// absolute path.
pub(super) fn prepare_destination(destination: &Utf8Path) -> Result<Utf8PathBuf, CollectSpecError> {
    let absolute = absolute_destination(destination)?;
    Dir::create_ambient_dir_all(&absolute, ambient_authority()).map_err(|err| {
        CollectSpecError::DestinationIo {
            path: destination.to_path_buf(),
            message: err.to_string(),
        }
    })?;
    let directory = Dir::open_ambient_dir(&absolute, ambient_authority()).map_err(|err| {
        CollectSpecError::DestinationIo {
            path: destination.to_path_buf(),
            message: err.to_string(),
        }
    })?;
    ensure_empty(&directory, destination)?;
    canonical_destination(&absolute, destination)
}

/// Makes a relative destination absolute against the process working directory.
pub(super) fn absolute_destination(
    destination: &Utf8Path,
) -> Result<Utf8PathBuf, CollectSpecError> {
    if destination.is_absolute() {
        return Ok(destination.to_path_buf());
    }
    let raw_cwd = std::env::current_dir().map_err(|err| CollectSpecError::WorkingDirectory {
        message: err.to_string(),
    })?;
    let cwd =
        Utf8PathBuf::from_path_buf(raw_cwd).map_err(|path| CollectSpecError::WorkingDirectory {
            message: format!("working directory is not UTF-8: {}", path.display()),
        })?;
    Ok(cwd.join(destination))
}

/// Rejects a destination that already holds entries.
fn ensure_empty(directory: &Dir, destination: &Utf8Path) -> Result<(), CollectSpecError> {
    let mut entries = directory
        .entries()
        .map_err(|err| CollectSpecError::DestinationIo {
            path: destination.to_path_buf(),
            message: err.to_string(),
        })?;
    match entries.next() {
        None => Ok(()),
        Some(Err(err)) => Err(CollectSpecError::DestinationIo {
            path: destination.to_path_buf(),
            message: err.to_string(),
        }),
        Some(Ok(_)) => Err(CollectSpecError::DestinationNotEmpty {
            path: destination.to_path_buf(),
        }),
    }
}

/// Returns the canonical absolute path of an existing `absolute` directory.
///
/// Ambient-aware canonicalization resolves every symlink, including an
/// absolute target that capability-relative resolution would refuse. Callers
/// open capability handles below the returned path afterwards.
pub(super) fn canonical_destination(
    absolute: &Utf8Path,
    original: &Utf8Path,
) -> Result<Utf8PathBuf, CollectSpecError> {
    absolute
        .canonicalize_utf8()
        .map_err(|err| CollectSpecError::DestinationIo {
            path: original.to_path_buf(),
            message: err.to_string(),
        })
}
