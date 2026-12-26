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

/// Returns the current account's security identifier for `icacls`.
///
/// A SID is pure ASCII (`S-1-5-21-...`), so the SID is scanned directly from
/// the raw bytes of `whoami /user` rather than decoding the whole line; an
/// account name in another language can use a non-UTF-8 code page and must not
/// prevent the grant from being built.
#[cfg(windows)]
fn current_sid() -> Result<String, String> {
    let output = std::process::Command::new("whoami")
        .arg("/user")
        .output()
        .map_err(|err| format!("whoami could not start: {err}"))?;
    if !output.status.success() {
        return Err(format!(
            "whoami failed ({}): {}",
            output.status,
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    extract_sid(&output.stdout)
}

/// Extracts the last `S-<digits>(-<digits>)*` token from raw `whoami` output.
///
/// Scanning bytes rather than decoding the line keeps the SID extraction
/// independent of the account-name code page.
#[cfg(any(windows, test))]
pub(super) fn extract_sid(bytes: &[u8]) -> Result<String, String> {
    let mut end = bytes.len();
    while end >= 2 {
        if let Some(candidate) = sid_starting_at(bytes, end - 2) {
            return Ok(candidate);
        }
        end -= 1;
    }
    Err(String::from(
        "whoami output did not contain a security identifier",
    ))
}

/// Returns the SID beginning at `start` when `bytes` holds `S-` followed by
/// digits and hyphens there.
#[cfg(any(windows, test))]
fn sid_starting_at(bytes: &[u8], start: usize) -> Option<String> {
    let after_prefix = start.checked_add(2)?;
    if bytes.get(start..after_prefix)? != b"S-" {
        return None;
    }
    let mut cursor = after_prefix;
    while bytes.get(cursor).copied().is_some_and(is_sid_byte) {
        cursor += 1;
    }
    std::str::from_utf8(bytes.get(start..cursor)?)
        .ok()
        .map(str::to_owned)
}

/// Reports whether `byte` can appear inside the numeric part of a SID.
#[cfg(any(windows, test))]
const fn is_sid_byte(byte: u8) -> bool { byte.is_ascii_digit() || byte == b'-' }

/// Replaces `path`'s access control list with one full-control entry for the
/// current account and no inherited entries.
#[cfg(windows)]
fn run_icacls(path: &std::path::Path, rights: &str) -> Result<(), String> {
    let sid = current_sid()?;
    let grant = format!("*{sid}:{rights}");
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

#[cfg(test)]
mod tests {
    //! Unit tests for raw `whoami` SID extraction.

    use super::*;

    /// A `whoami /user` line with an ASCII account yields its SID.
    #[test]
    fn extracts_the_sid_from_an_ascii_account_line() {
        let line = b"USER INFORMATION\n\nUser Name        SID\n================ ==============================================\ndesktop\\alice    S-1-5-21-100-200-300-1001\n";

        assert_eq!(
            extract_sid(line).expect("line carries a SID"),
            "S-1-5-21-100-200-300-1001"
        );
    }

    /// Non-UTF-8 bytes in the account name do not prevent SID extraction.
    #[test]
    fn extracts_the_sid_when_the_account_name_is_not_utf8() {
        let mut line = Vec::from(b"desktop\\j".as_slice());
        line.push(0xf6);
        line.extend_from_slice(b"rg    S-1-5-21-7-8-9-1001\n");

        assert_eq!(
            extract_sid(&line).expect("SID survives an undecodable account name"),
            "S-1-5-21-7-8-9-1001"
        );
    }

    /// Output without a SID is reported, not guessed.
    #[test]
    fn missing_sid_is_reported() {
        let error = extract_sid(b"no identifier here").expect_err("no SID present");

        assert!(
            error.contains("did not contain a security identifier"),
            "{error}"
        );
    }
}
