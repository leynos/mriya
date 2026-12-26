//! Native access-control preservation for configuration replacement.
//!
//! These helpers run after the target mode has been inherited and before the
//! temporary file is renamed over the target, so a copied ACL is not rewritten
//! by a later `chmod`. Platform-specific implementations preserve the native
//! ACL where the platform exposes a descriptor-bound API and otherwise refuse
//! targets whose readers cannot be described by the mode alone.

use camino::Utf8Path;
use cap_std::fs_utf8::Dir;

use super::{ConfigStoreError, access::Names};

/// Preserves the target's access controls on the replacement.
///
/// The writer calls this after restoring the target's permission mode, because
/// a final `chmod` would otherwise rewrite a copied POSIX ACL mask or NFSv4
/// ACL. Each platform first checks whether the target exists; an absent target
/// is a new file with no inherited state to preserve.
///
/// # Errors
///
/// Returns a cleanup error when the target cannot be inspected or its access
/// controls cannot be copied; the replacement is removed before the error is
/// returned.
#[cfg(target_os = "linux")]
pub(super) fn preserve_access_controls(
    dir: &Dir,
    names: &Names<'_>,
    path: &Utf8Path,
) -> Result<(), ConfigStoreError> {
    match dir.metadata(names.target) {
        Ok(_) => copy_acl(dir, names, path),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(err) => {
            drop(dir.remove_file(names.replacement));
            Err(ConfigStoreError::Io {
                path: path.to_path_buf(),
                message: err.to_string(),
            })
        }
    }
}

/// Refuses a replacement whose native ACLs cannot be preserved.
///
/// macOS does not use the POSIX `system.posix_acl_access` attribute, so this
/// platform only allows replacing a file that grants no group or other
/// access; such a file's mode fully describes its readers. The preflight check
/// in [`super::write::write_config`] has already inspected the target and
/// temporary file ACLs; this arm rechecks the mode after permission
/// inheritance.
#[cfg(target_os = "macos")]
pub(super) fn preserve_access_controls(
    dir: &Dir,
    names: &Names<'_>,
    path: &Utf8Path,
) -> Result<(), ConfigStoreError> {
    use cap_std::fs::PermissionsExt;

    let target = match dir.metadata(names.target) {
        Ok(target) => target,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(err) => {
            drop(dir.remove_file(names.replacement));
            return Err(ConfigStoreError::Io {
                path: path.to_path_buf(),
                message: err.to_string(),
            });
        }
    };
    if target.permissions().mode() & 0o077 != 0 {
        drop(dir.remove_file(names.replacement));
        return Err(ConfigStoreError::AccessControlUnsupported {
            path: path.to_path_buf(),
        });
    }
    Ok(())
}

/// Preserves FreeBSD native ACLs on the replacement before it is published.
///
/// FreeBSD is a release target and uses native NFSv4 or POSIX.1e ACLs, which
/// cannot be copied through the permission mode restored later. The target and
/// replacement are opened through the capability directory and their ACLs are
/// transferred descriptor to descriptor. If the filesystem supports neither
/// ACL model, the writer falls back to refusing a target that grants group or
/// other access, while leaving ACL-free owner-only updates working.
#[cfg(target_os = "freebsd")]
pub(super) fn preserve_access_controls(
    dir: &Dir,
    names: &Names<'_>,
    path: &Utf8Path,
) -> Result<(), ConfigStoreError> {
    use std::os::fd::AsFd as _;

    let target_metadata = match dir.metadata(names.target) {
        Ok(target) => target,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(err) => {
            drop(dir.remove_file(names.replacement));
            return Err(ConfigStoreError::Io {
                path: path.to_path_buf(),
                message: err.to_string(),
            });
        }
    };
    let target = dir.open(names.target).map_err(|err| {
        drop(dir.remove_file(names.replacement));
        ConfigStoreError::Io {
            path: path.to_path_buf(),
            message: err.to_string(),
        }
    })?;
    let replacement = dir.open(names.replacement).map_err(|err| {
        drop(dir.remove_file(names.replacement));
        ConfigStoreError::Io {
            path: path.to_path_buf(),
            message: err.to_string(),
        }
    })?;
    match super::freebsd_acl::copy_acl(target.as_fd(), replacement.as_fd()) {
        Ok(super::freebsd_acl::Outcome::Copied) => return Ok(()),
        Ok(super::freebsd_acl::Outcome::Unsupported) => {}
        Err(err) => {
            drop(dir.remove_file(names.replacement));
            return Err(ConfigStoreError::Io {
                path: path.to_path_buf(),
                message: err.to_string(),
            });
        }
    }
    use cap_std::fs::PermissionsExt;
    if target_metadata.permissions().mode() & 0o077 != 0 {
        drop(dir.remove_file(names.replacement));
        return Err(ConfigStoreError::AccessControlUnsupported {
            path: path.to_path_buf(),
        });
    }
    Ok(())
}

/// Prevents a replacement from silently dropping group or other access on
/// Unix platforms without a native ACL implementation.
///
/// Platforms outside Linux, macOS and FreeBSD have no native ACL reader here,
/// so the writer refuses any existing target that grants group or other
/// access while leaving an ACL-free owner-only update working.
#[cfg(all(
    unix,
    not(any(target_os = "linux", target_os = "macos", target_os = "freebsd"))
))]
pub(super) fn preserve_access_controls(
    dir: &Dir,
    names: &Names<'_>,
    path: &Utf8Path,
) -> Result<(), ConfigStoreError> {
    use cap_std::fs::PermissionsExt;

    let target = match dir.metadata(names.target) {
        Ok(target) => target,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(err) => {
            drop(dir.remove_file(names.replacement));
            return Err(ConfigStoreError::Io {
                path: path.to_path_buf(),
                message: err.to_string(),
            });
        }
    };
    if target.permissions().mode() & 0o077 != 0 {
        drop(dir.remove_file(names.replacement));
        return Err(ConfigStoreError::AccessControlUnsupported {
            path: path.to_path_buf(),
        });
    }
    Ok(())
}

/// Leaves access controls unchanged on non-Unix platforms.
#[cfg(not(unix))]
pub(super) fn preserve_access_controls(
    _dir: &Dir,
    _names: &Names<'_>,
    _path: &Utf8Path,
) -> Result<(), ConfigStoreError> {
    Ok(())
}

/// Reports whether an opened macOS file carries native ACL entries.
///
/// The ACL is read from the exact open descriptor through the native
/// `acl_get_fd_np` API, so a redirected path or a directory swap cannot
/// substitute another file between the check and the object the writer holds.
/// An ACL-free file, including one with an explicitly empty ACL, yields no
/// entries; any allow or deny entry is reported.
///
/// # Errors
///
/// Returns an I/O error when the ACL cannot be read, so a write never proceeds
/// past an unreadable access-control state.
#[cfg(target_os = "macos")]
pub(super) fn has_macos_acl(
    file: &cap_std::fs_utf8::File,
    label: &Utf8Path,
) -> Result<bool, ConfigStoreError> {
    use std::os::fd::AsFd as _;

    #[cfg(test)]
    if super::macos_acl::take_forced_failure() {
        return Err(ConfigStoreError::Io {
            path: label.to_path_buf(),
            message: String::from("injected ACL read failure"),
        });
    }
    super::macos_acl::has_acl(file.as_fd()).map_err(|err| ConfigStoreError::Io {
        path: label.to_path_buf(),
        message: err.to_string(),
    })
}

/// Copies the target's access ACL onto the replacement.
///
/// A configuration holding a secret key may use an ACL to grant one named
/// user access while denying the owning group. Publishing a replacement
/// without that ACL would widen access, so an unreadable or uncopyable ACL
/// fails the update instead.
#[cfg(target_os = "linux")]
fn copy_acl(dir: &Dir, names: &Names<'_>, path: &Utf8Path) -> Result<(), ConfigStoreError> {
    use rustix::fs::{Mode, OFlags, XattrFlags, fgetxattr, fremovexattr, fsetxattr};

    #[cfg(test)]
    if failure_injection::take() {
        return Err(ConfigStoreError::Io {
            path: path.to_path_buf(),
            message: String::from("injected ACL copy failure"),
        });
    }

    let open = |name: &str| {
        // Read-only is sufficient for metadata xattrs and avoids failing on a
        // target restored to a read-only mode such as 0400. Both attributes
        // are changed through the descriptor, never through a path.
        rustix::fs::openat(dir, name, OFlags::RDONLY | OFlags::CLOEXEC, Mode::empty()).map_err(
            |err| ConfigStoreError::Io {
                path: path.to_path_buf(),
                message: err.to_string(),
            },
        )
    };
    let target = open(names.target)?;
    let replacement = open(names.replacement)?;
    let mut buffer = vec![0_u8; 4096];
    let size = match fgetxattr(&target, "system.posix_acl_access", &mut buffer) {
        Ok(size) => size,
        // No ACL is set. A default ACL on the directory may still have been
        // inherited by the replacement, so remove it rather than leave it to
        // be enabled by the target mode.
        Err(err) if is_missing_attribute(err) => {
            match fremovexattr(&replacement, "system.posix_acl_access") {
                Ok(()) | Err(rustix::io::Errno::NODATA | rustix::io::Errno::NOTSUP) => {
                    return Ok(());
                }
                Err(remove_error) => {
                    drop(dir.remove_file(names.replacement));
                    return Err(ConfigStoreError::Io {
                        path: path.to_path_buf(),
                        message: remove_error.to_string(),
                    });
                }
            }
        }
        Err(err) => {
            drop(dir.remove_file(names.replacement));
            return Err(ConfigStoreError::Io {
                path: path.to_path_buf(),
                message: err.to_string(),
            });
        }
    };
    let Some(acl) = buffer.get(..size) else {
        drop(dir.remove_file(names.replacement));
        return Err(ConfigStoreError::Io {
            path: path.to_path_buf(),
            message: String::from("the ACL size exceeds the read buffer"),
        });
    };
    fsetxattr(
        &replacement,
        "system.posix_acl_access",
        acl,
        XattrFlags::empty(),
    )
    .map_err(|err| {
        drop(dir.remove_file(names.replacement));
        ConfigStoreError::Io {
            path: path.to_path_buf(),
            message: err.to_string(),
        }
    })
}

/// Reports whether `err` means the file or filesystem has no access ACL.
#[cfg(target_os = "linux")]
const fn is_missing_attribute(err: rustix::io::Errno) -> bool {
    matches!(err, rustix::io::Errno::NODATA | rustix::io::Errno::NOTSUP)
}

/// Test-only switch for a failed Linux ACL copy.
#[cfg(all(test, target_os = "linux"))]
mod failure_injection {
    use std::cell::Cell;

    thread_local! {
        /// Whether the next ACL copy on this thread should fail.
        static FAIL_NEXT_COPY: Cell<bool> = const { Cell::new(false) };
    }

    /// Arms the next ACL copy on the current thread to fail.
    pub(super) fn arm() { FAIL_NEXT_COPY.with(|flag| flag.set(true)); }

    /// Returns and clears the failure switch for this thread.
    pub(super) fn take() -> bool { FAIL_NEXT_COPY.with(|flag| flag.replace(false)) }
}

/// Makes the next Linux ACL copy on the current thread fail.
#[cfg(all(test, target_os = "linux"))]
pub(super) fn fail_next_acl_copy() { failure_injection::arm(); }
