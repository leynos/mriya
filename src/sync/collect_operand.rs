//! Collection operand and helper construction for reverse transfers.
//!
//! These helpers normalize a configured workspace path for the workspace root
//! guard, provide the temporary `--files-from` list that selects one declared
//! path, render a remote host for that operand, and escape wildcard
//! metacharacters for secluded rsync arguments.

use std::net::IpAddr;

use camino::{Utf8Path, Utf8PathBuf};
use cap_std::{ambient_authority, fs_utf8::Dir};
use uuid::Uuid;

use super::SyncError;

/// Normalizes the configured workspace path for the workspace root guard.
///
/// Lexical `.` components and repeated slashes in `remote_path` are removed,
/// because the guard opens the workspace root and passes it to `test -L`, `cd`
/// and `/proc/self/fd` checks. Normalizing only this operand leaves
/// `remote_path` unchanged for ordinary sync and remote-command runs, while a
/// workspace path such as `/tmp/./workspace` still produces
/// `/tmp/workspace`. A relative `.` workspace stays `.`, and an absolute root
/// workspace produces `/`.
///
/// The reverse transfer uses `.` as its remote operand after the guard changes
/// directory through an open descriptor for this root, and selects the declared
/// path through a `--files-from` list. This prevents both a replaced workspace
/// root and a replaced intermediate component from redirecting the transfer
/// outside the workspace.
///
/// # Parameters
/// - `remote_path`: configured remote workspace path.
///
/// # Returns
/// The normalized workspace root handed to the guard.
pub(super) fn collection_workspace_root(remote_path: &str) -> String {
    normalize_workspace_path(remote_path)
}

/// A temporary local `--files-from` list containing one declared path.
///
/// The list lives in the local destination so it can be removed as soon as
/// the transfer returns, including on failure. Entries are NUL-terminated so
/// names with newlines, quotes or leading dashes reach rsync literally.
pub(super) struct FilesFromList {
    /// Capability over the destination that holds the list.
    directory: Dir,
    /// File name below the destination.
    name: String,
    /// Absolute path passed to rsync as `--files-from`.
    path: Utf8PathBuf,
}

impl FilesFromList {
    /// Creates a list in `destination` selecting `relative_path`.
    ///
    /// # Errors
    ///
    /// Returns [`SyncError::FilesFromUnavailable`] when the destination cannot
    /// be opened or the list file cannot be written.
    pub(super) fn create(destination: &Utf8Path, relative_path: &str) -> Result<Self, SyncError> {
        let directory =
            Dir::open_ambient_dir(destination, ambient_authority()).map_err(|error| {
                SyncError::FilesFromUnavailable {
                    message: format!("cannot open the destination: {error}"),
                }
            })?;
        let name = format!(".mriya-files-from-{}", Uuid::new_v4().simple());
        let entry = relative_path.strip_prefix("./").unwrap_or(relative_path);
        let mut content = Vec::with_capacity(entry.len() + 1);
        content.extend_from_slice(entry.as_bytes());
        content.push(0);
        directory
            .write(&name, &content)
            .map_err(|error| SyncError::FilesFromUnavailable {
                message: format!("cannot write the list: {error}"),
            })?;
        let path = destination.join(&name);
        Ok(Self {
            directory,
            name,
            path,
        })
    }

    /// Returns the absolute list path handed to `--files-from`.
    pub(super) fn path(&self) -> &Utf8Path { &self.path }
}

impl Drop for FilesFromList {
    fn drop(&mut self) {
        // The list is disposable; a cleanup failure must not mask the transfer
        // result. `remove_file` never follows a symlink at the leaf name.
        drop(self.directory.remove_file(&self.name));
    }
}

/// Removes empty and `.` components from a configured workspace path.
///
/// Absolute paths keep their leading slash, a relative path made only of `.`
/// components becomes `.`, and dots inside names such as `work.space` are
/// retained.
pub(super) fn normalize_workspace_path(remote_path: &str) -> String {
    let is_absolute = remote_path.starts_with('/');
    let components: Vec<&str> = remote_path
        .split('/')
        .filter(|component| !component.is_empty() && *component != ".")
        .collect();
    if is_absolute {
        format!("/{}", components.join("/"))
    } else if components.is_empty() {
        String::from(".")
    } else {
        components.join("/")
    }
}

/// Renders an IP address for an rsync remote operand.
///
/// rsync splits `host:path` at the first colon, so an IPv6 address must be
/// enclosed in square brackets; an IPv4 address is left unchanged.
pub(super) fn remote_host(ip: IpAddr) -> String {
    match ip {
        IpAddr::V4(address) => address.to_string(),
        IpAddr::V6(address) => format!("[{address}]"),
    }
}

/// Escapes rsync wildcard metacharacters so `--secluded-args` transfers the
/// literal path on the guest.
///
/// With `-s`, the remote rsync treats `*`, `?` and `[` in a source operand as
/// a glob pattern and expands it against the guest filesystem. Prefixing each
/// metacharacter with a backslash requests the literal name. A declared path
/// cannot contain a backslash (`CollectPath::parse` rejects it), so an escape
/// added here can never be confused with a literal backslash in the name.
pub(super) fn escape_remote_glob(operand: &str) -> String {
    let mut escaped = String::with_capacity(operand.len());
    for character in operand.chars() {
        if matches!(character, '*' | '?' | '[') {
            escaped.push('\\');
        }
        escaped.push(character);
    }
    escaped
}
