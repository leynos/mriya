//! Platform-specific restriction of the ephemeral key's directory and file.
//!
//! Unix uses file modes `0700` and `0600`. Windows has no mode bits, so the
//! directory and private key receive a protected DACL that grants only the
//! current account full control, applied with the system `icacls` utility. A
//! platform where neither mechanism exists refuses to write the key rather
//! than leaving it readable by other accounts.

use camino::Utf8Path;

use super::SshAccessError;

/// Unix mode of the guard's temporary directory.
#[cfg(unix)]
const DIRECTORY_MODE: u32 = 0o700;
/// Unix mode of the private key file.
#[cfg(unix)]
const PRIVATE_KEY_MODE: u32 = 0o600;

/// Restricts a freshly created temporary directory to the current user.
///
/// # Errors
///
/// Returns [`SshAccessError::TempDirectory`] when the directory permissions
/// cannot be restricted, or when the platform has no supported restriction.
pub(super) fn restrict_directory(directory: &tempfile::TempDir) -> Result<(), SshAccessError> {
    restrict_directory_impl(directory.path())
}

/// Platform-specific directory restriction.
#[cfg(unix)]
fn restrict_directory_impl(path: &std::path::Path) -> Result<(), SshAccessError> {
    use cap_std::{
        ambient_authority,
        fs::{Permissions, PermissionsExt as _},
    };

    let cap_dir = cap_std::fs::Dir::open_ambient_dir(path, ambient_authority()).map_err(|err| {
        SshAccessError::TempDirectory {
            message: err.to_string(),
        }
    })?;
    cap_dir
        .set_permissions(".", Permissions::from_mode(DIRECTORY_MODE))
        .map_err(|err| SshAccessError::TempDirectory {
            message: format!("cannot restrict directory permissions: {err}"),
        })
}

/// Windows directory restriction through `icacls`.
#[cfg(windows)]
fn restrict_directory_impl(path: &std::path::Path) -> Result<(), SshAccessError> {
    restrict_windows_directory(path)
}

/// Unsupported-platform directory restriction.
#[cfg(not(any(unix, windows)))]
fn restrict_directory_impl(path: &std::path::Path) -> Result<(), SshAccessError> {
    let _ = path;
    Err(SshAccessError::TempDirectory {
        message: String::from(
            "cannot restrict directory permissions on this platform; refusing to write a private key",
        ),
    })
}

/// Applies the Unix file mode to the private key's open options.
pub(super) fn set_file_mode(options: &mut cap_std::fs_utf8::OpenOptions) {
    #[cfg(unix)]
    {
        use cap_std::fs::OpenOptionsExt as _;
        options.mode(PRIVATE_KEY_MODE);
    }
    #[cfg(not(unix))]
    let _ = options;
}

/// Restricts the private key file to the current user.
///
/// # Errors
///
/// Returns [`SshAccessError::KeyPermissions`] when the file permissions cannot
/// be restricted.
pub(super) fn restrict_file(
    root: &Utf8Path,
    name: &str,
    dir: &cap_std::fs_utf8::Dir,
) -> Result<(), SshAccessError> {
    #[cfg(unix)]
    {
        use cap_std::fs::{Permissions, PermissionsExt as _};

        let _ = root;
        dir.set_permissions(name, Permissions::from_mode(PRIVATE_KEY_MODE))
            .map_err(|err| SshAccessError::KeyPermissions {
                message: err.to_string(),
            })
    }
    #[cfg(windows)]
    {
        let _ = dir;
        restrict_windows_file(root.join(name).as_std_path())
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = (root, name, dir);
        Err(SshAccessError::KeyPermissions {
            message: String::from("cannot restrict private key permissions on this platform"),
        })
    }
}

/// Restricts a Windows directory to the current account with inheritance
/// removed, so no inherited entry can read it.
#[cfg(windows)]
fn restrict_windows_directory(path: &std::path::Path) -> Result<(), SshAccessError> {
    run_icacls(path, "(OI)(CI)F").map_err(|message| SshAccessError::TempDirectory { message })
}

/// Restricts a Windows file to the current account with inheritance removed.
#[cfg(windows)]
fn restrict_windows_file(path: &std::path::Path) -> Result<(), SshAccessError> {
    run_icacls(path, "F").map_err(|message| SshAccessError::KeyPermissions { message })
}

/// Resolves the current account name in `DOMAIN\user` form for `icacls`.
#[cfg(windows)]
fn current_account() -> Result<String, String> {
    let output = std::process::Command::new("whoami")
        .output()
        .map_err(|err| format!("whoami could not start: {err}"))?;
    if !output.status.success() {
        return Err(format!(
            "whoami failed ({}): {}",
            output.status,
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    let account = String::from_utf8_lossy(&output.stdout).trim().to_owned();
    if account.is_empty() {
        return Err(String::from("whoami returned an empty account name"));
    }
    Ok(account)
}

/// Replaces `path`'s access control list with one full-control entry for the
/// current account and no inherited entries.
#[cfg(windows)]
fn run_icacls(path: &std::path::Path, rights: &str) -> Result<(), String> {
    let account = current_account()?;
    let grant = format!("{account}:{rights}");
    let output = std::process::Command::new("icacls")
        .arg(path)
        .arg("/inheritance:r")
        .arg("/grant:r")
        .arg(&grant)
        .output()
        .map_err(|err| format!("icacls could not start: {err}"))?;
    if output.status.success() {
        Ok(())
    } else {
        Err(format!(
            "icacls failed ({}): {}",
            output.status,
            String::from_utf8_lossy(&output.stderr).trim()
        ))
    }
}
