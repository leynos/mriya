//! Resolution, creation and canonicalization of the local collection
//! destination.
//!
//! The destination is created when absent and must be empty when present. Its
//! canonical absolute path is stored on the request so a local operand that
//! contains `:` is never read as a remote rsync operand. The root used for
//! canonicalization is derived from the destination's own prefix, so Unix
//! root, Windows drive and UNC paths take the same code path.

use std::io;

use camino::{Utf8Component, Utf8Components, Utf8Path, Utf8PathBuf, Utf8PrefixComponent};
use cap_std::{ambient_authority, fs_utf8::Dir};

use super::CollectSpecError;

/// Separator written after a Windows path prefix.
///
/// Unix paths carry no prefix component, so this value is unreachable there.
#[cfg(not(windows))]
const PREFIX_SEPARATOR: char = '/';

/// Separator written after a Windows path prefix.
#[cfg(windows)]
const PREFIX_SEPARATOR: char = '\\';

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

/// Splits an absolute path into the root to open and the relative remainder.
///
/// For example, `/tmp/artefacts` yields `/` and `tmp/artefacts`, while a
/// Windows drive path `C:\artefacts` yields `C:\` and `artefacts`. Returns
/// `None` for a path that has no root component.
pub(super) fn split_root(absolute: &Utf8Path) -> Option<(Utf8PathBuf, Utf8PathBuf)> {
    let mut components = absolute.components();
    let root = take_root(components.next()?, &mut components)?;
    let relative = relative_from(components)?;
    Some((root, relative))
}

/// Consumes the root components and returns the filesystem root path.
///
/// Returns `None` when the path does not begin with a root or drive prefix
/// followed by a root separator.
fn take_root(first: Utf8Component<'_>, components: &mut Utf8Components<'_>) -> Option<Utf8PathBuf> {
    match first {
        Utf8Component::RootDir => Some(Utf8PathBuf::from("/")),
        Utf8Component::Prefix(prefix) => prefix_root(prefix, components),
        Utf8Component::CurDir | Utf8Component::ParentDir | Utf8Component::Normal(_) => None,
    }
}

/// Consumes the root separator after a Windows drive or UNC prefix.
fn prefix_root(
    prefix: Utf8PrefixComponent<'_>,
    components: &mut Utf8Components<'_>,
) -> Option<Utf8PathBuf> {
    match components.next()? {
        Utf8Component::RootDir => Some(Utf8PathBuf::from(format!(
            "{}{PREFIX_SEPARATOR}",
            prefix.as_str()
        ))),
        Utf8Component::Prefix(_)
        | Utf8Component::CurDir
        | Utf8Component::ParentDir
        | Utf8Component::Normal(_) => None,
    }
}

/// Folds the components below the root into a relative path.
fn relative_from(components: Utf8Components<'_>) -> Option<Utf8PathBuf> {
    let mut relative = Utf8PathBuf::new();
    for component in components {
        match component {
            Utf8Component::Normal(part) => relative.push(part),
            Utf8Component::CurDir => {}
            Utf8Component::ParentDir => relative.push(".."),
            Utf8Component::RootDir | Utf8Component::Prefix(_) => return None,
        }
    }
    Some(relative)
}

/// Returns the canonical absolute path of an existing `absolute` directory.
pub(super) fn canonical_destination(
    absolute: &Utf8Path,
    original: &Utf8Path,
) -> Result<Utf8PathBuf, CollectSpecError> {
    let io_error = |err: io::Error| CollectSpecError::DestinationIo {
        path: original.to_path_buf(),
        message: err.to_string(),
    };
    let Some((root_path, relative)) = split_root(absolute) else {
        return Err(io_error(io::Error::other(
            "destination is not rooted at a filesystem root",
        )));
    };
    let root = Dir::open_ambient_dir(&root_path, ambient_authority()).map_err(io_error)?;
    if relative.as_str().is_empty() {
        return Ok(root_path);
    }
    let canonical = root.canonicalize(&relative).map_err(io_error)?;
    if canonical.as_str().is_empty() || canonical.as_str() == "." {
        return Ok(root_path);
    }
    let mut resolved = root_path;
    resolved.push(&canonical);
    Ok(resolved)
}
