//! Collection operand and helper construction for reverse transfers.
//!
//! These helpers turn a configured workspace path and a declared relative
//! path into one rsync operand, render a remote host for that operand, and
//! escape wildcard metacharacters for secluded rsync arguments.

use std::net::IpAddr;

/// Builds the rsync remote operand that mirrors `relative_path` below the
/// local destination through the `/./` anchor.
///
/// Lexical `.` components and repeated slashes in `remote_path` are removed
/// before the anchor is appended, because rsync treats the first `/./` as the
/// relative-path anchor. Normalizing only here leaves `remote_path` unchanged
/// for ordinary sync and remote-command runs, while a workspace path such as
/// `/tmp/./workspace` still produces `/tmp/workspace/./results`. A relative
/// `.` workspace keeps the relative operand `././results`, and an absolute
/// root workspace produces `/./results`.
///
/// # Parameters
/// - `remote_path`: configured remote workspace path.
/// - `relative_path`: validated path below the workspace.
///
/// # Returns
/// The operand to place after `user@host:` in the reverse rsync call.
pub(super) fn build_collection_operand(remote_path: &str, relative_path: &str) -> String {
    let normalized = normalize_workspace_path(remote_path);
    let base = normalized.trim_end_matches('/');
    let relative = relative_path.trim_start_matches("./");
    format!("{base}/./{relative}")
}

/// Removes empty and `.` components from a configured workspace path.
///
/// Absolute paths keep their leading slash, a relative path made only of `.`
/// components becomes `.`, and dots inside names such as `work.space` are
/// retained.
fn normalize_workspace_path(remote_path: &str) -> String {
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
