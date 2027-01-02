//! Collection operand and helper construction for reverse transfers.
//!
//! These helpers normalize a configured workspace path for the workspace root
//! guard, validate the local destination, build anchored filter rules that
//! select one declared path during a reverse transfer, render a remote host for
//! that operand, and escape wildcard metacharacters for secluded rsync
//! arguments.

use std::net::IpAddr;

use camino::Utf8Path;
use cap_std::{ambient_authority, fs_utf8::Dir};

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
/// path through anchored include filters. This prevents both a replaced
/// workspace root and a replaced intermediate component from redirecting the
/// transfer outside the workspace.
///
/// # Parameters
/// - `remote_path`: configured remote workspace path.
///
/// # Returns
/// The normalized workspace root handed to the guard.
pub(super) fn collection_workspace_root(remote_path: &str) -> String {
    normalize_workspace_path(remote_path)
}

/// Verifies that the local destination directory can be opened before
/// building a transfer.
///
/// The transfer no longer writes a temporary `--files-from` list into the
/// destination, so this check reports an unusable destination as a collection
/// error before rsync is spawned.
pub(super) fn ensure_destination_available(destination: &Utf8Path) -> Result<(), SyncError> {
    Dir::open_ambient_dir(destination, ambient_authority())
        .map(|_directory| ())
        .map_err(|error| SyncError::DestinationUnavailable {
            message: format!("cannot open the destination: {error}"),
        })
}

/// Builds anchored rsync include rules that select `relative_path` from the
/// workspace root and exclude everything else.
///
/// The source is `.`, so every ancestor of the declared path must be included
/// explicitly for rsync to descend into it. Including the declared path itself
/// and its recursion matches a directory's contents while excluding sibling
/// entries. Wildcard metacharacters are escaped so a literal file name cannot
/// expand into a different path on the guest. A leading `./` and trailing
/// slashes are removed because they do not change the declared path.
pub(super) fn collection_filter_rules(relative_path: &str) -> Vec<String> {
    let trimmed = relative_path.trim_end_matches('/');
    let normalized = trimmed.strip_prefix("./").unwrap_or(trimmed);
    let mut rules = Vec::new();
    let mut prefix = String::new();
    for component in normalized.split('/').filter(|part| !part.is_empty()) {
        prefix.push('/');
        prefix.push_str(&escape_filter_pattern(component));
        rules.push(format!("--include={prefix}"));
    }
    if !prefix.is_empty() {
        rules.push(format!("--include={prefix}/***"));
    }
    rules.push(String::from("--exclude=*"));
    rules
}

/// Escapes rsync filter wildcard metacharacters in one path component.
///
/// Rsync enables backslash escaping in a filter rule only when the pattern
/// contains `*`, `?` or `[`. A lone `]` is literal in both wildcard and
/// non-wildcard rules, so escaping it would produce a literal backslash that
/// excludes a valid name such as `results]`. A component with a wildcard
/// therefore escapes every metacharacter, including `]`; a component without
/// one is already literal. `CollectPath` rejects backslashes, but escaping a
/// backslash inside a wildcard component keeps the helper correct for the
/// public `fetch` API.
fn escape_filter_pattern(component: &str) -> String {
    let has_wildcard = component
        .chars()
        .any(|character| matches!(character, '*' | '?' | '['));
    if !has_wildcard {
        return component.to_owned();
    }
    let mut escaped = String::with_capacity(component.len());
    for character in component.chars() {
        if matches!(character, '\\' | '*' | '?' | '[' | ']') {
            escaped.push('\\');
        }
        escaped.push(character);
    }
    escaped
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
