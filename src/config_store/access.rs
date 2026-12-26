//! Ownership and access-control preservation for configuration writes.

use camino::Utf8Path;
use cap_std::fs_utf8::Dir;

use super::ConfigStoreError;

/// The target and temporary file names involved in one replacement.
pub(super) struct Names<'a> {
    /// Existing configuration file name.
    pub(super) target: &'a str,
    /// Temporary replacement file name.
    pub(super) replacement: &'a str,
}

/// Refuses to replace a symbolic-link configuration file.
///
/// A rename replaces the directory entry, so writing through the link would
/// silently turn it into a regular file and stop updating its referent.
pub(super) fn refuse_symlink(
    dir: &Dir,
    names: &Names<'_>,
    path: &Utf8Path,
) -> Result<(), ConfigStoreError> {
    match dir.symlink_metadata(names.target) {
        Ok(metadata) if metadata.file_type().is_symlink() => Err(ConfigStoreError::Symlinked {
            path: path.to_path_buf(),
        }),
        Ok(_) => Ok(()),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(ConfigStoreError::Io {
            path: path.to_path_buf(),
            message: err.to_string(),
        }),
    }
}

/// Refuses a replacement that would change the configuration file's owner.
///
/// A privileged update of a user-owned file would otherwise leave the new
/// file owned by the writer, locking the original owner out.
#[cfg(unix)]
pub(super) fn ensure_owner(
    dir: &Dir,
    names: &Names<'_>,
    path: &Utf8Path,
) -> Result<(), ConfigStoreError> {
    use cap_std::fs::MetadataExt;

    let target = match dir.metadata(names.target) {
        Ok(target) => target,
        // Only an absent target is the new-file case.
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(err) => {
            drop(dir.remove_file(names.replacement));
            return Err(ConfigStoreError::Io {
                path: path.to_path_buf(),
                message: err.to_string(),
            });
        }
    };
    let replacement = dir
        .metadata(names.replacement)
        .map_err(|err| ConfigStoreError::Io {
            path: path.to_path_buf(),
            message: err.to_string(),
        })?;
    let ownership = ownership_error(
        (target.uid(), target.gid()),
        (replacement.uid(), replacement.gid()),
        path,
    );
    if let Err(error) = ownership {
        // The replacement is discarded by the caller; never publish it.
        drop(dir.remove_file(names.replacement));
        return Err(error);
    }
    Ok(())
}

/// Decides whether replacing `path` would change its owner or group.
///
/// A differing owner would lock the original owner out, and ACL group entries
/// refer to the owning group, so a differing group would drop existing group
/// readers when the target mode is restored. The decision is separate from the
/// metadata lookup so it can be tested without root privileges.
#[cfg(unix)]
fn ownership_error(
    target: (u32, u32),
    replacement: (u32, u32),
    path: &Utf8Path,
) -> Result<(), ConfigStoreError> {
    if target.0 != replacement.0 {
        return Err(ConfigStoreError::OwnershipChanged {
            path: path.to_path_buf(),
        });
    }
    if target.1 != replacement.1 {
        return Err(ConfigStoreError::GroupChanged {
            path: path.to_path_buf(),
        });
    }
    Ok(())
}

/// Leaves ownership unchanged on non-Unix platforms.
#[cfg(not(unix))]
pub(super) fn ensure_owner(
    _dir: &Dir,
    _names: &Names<'_>,
    _path: &Utf8Path,
) -> Result<(), ConfigStoreError> {
    Ok(())
}

/// Copies the target's permissions onto its replacement before the rename.
///
/// A new file keeps the restricted mode `write_private` applied, because no
/// target mode exists to inherit.
#[cfg(unix)]
pub(super) fn inherit_permissions(
    dir: &Dir,
    names: &Names<'_>,
    path: &Utf8Path,
) -> Result<(), ConfigStoreError> {
    use cap_std::fs::{MetadataExt, Permissions, PermissionsExt};

    let (Ok(target), Ok(replacement)) =
        (dir.metadata(names.target), dir.metadata(names.replacement))
    else {
        return Ok(());
    };
    // A differing group was refused earlier, so the target mode can be
    // restored without widening group access.
    if target.gid() != replacement.gid() {
        return Ok(());
    }
    let mode = target.permissions().mode();
    dir.set_permissions(names.replacement, Permissions::from_mode(mode))
        .map_err(|err| ConfigStoreError::Io {
            path: path.to_path_buf(),
            message: err.to_string(),
        })
}

/// Leaves the replacement's default permissions on non-Unix platforms.
#[cfg(not(unix))]
pub(super) fn inherit_permissions(
    _dir: &Dir,
    _names: &Names<'_>,
    _path: &Utf8Path,
) -> Result<(), ConfigStoreError> {
    Ok(())
}

#[cfg(all(test, unix))]
#[path = "access_tests.rs"]
mod tests;
