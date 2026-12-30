//! Early workspace-boundary validation for declared collection paths.
//!
//! Collection paths are validated lexically, but the guest filesystem can
//! still resolve a component to a symbolic link. This module performs an early
//! check of every cumulative component with `[ -L ]`, so an already-present
//! symlink rejects the path before hashing or transferring anything. The same
//! boundary is enforced again at access time: workspace commands and the
//! reverse transfer first open the workspace root and reject a symlink or a
//! replaced root, the digest walk starts at that anchored root and rejects a
//! symlink prefix in the same command that hashes, and the reverse transfer
//! uses root-anchored include filters with no-follow transfers. The first
//! successful boundary check also reports the opened root's device and inode
//! identity, which later commands and the transfer wrapper verify so replacing
//! the root with another directory between commands is detected.

use mockable::Env;
use shell_escape::unix::escape;

use super::{guest::GuestDigest, report::CollectionPolicy, spec::CollectPath};
use crate::sync::{CommandRunner, RemoteCommandOutput, SyncError};

/// Exit status the guest boundary check uses when a component is a symlink or
/// the workspace root identity changed.
pub(super) const SYMLINK_COMPONENT_STATUS: i32 = 42;

/// Prefix of the boundary-check stdout line reporting the opened root identity.
const ROOT_IDENTITY_MARKER: &str = "mriya-root-identity=";

/// Outcome of one boundary-check command.
enum BoundaryOutcome {
    /// Every component of the declared path is not a symbolic link.
    Clear(Option<String>),
    /// The boundary was crossed or the workspace root changed.
    Rejected(String),
    /// The check itself failed and may be retried.
    Failed(String),
}

/// Checks that no component of `path` is a symbolic link in the guest
/// workspace, retrying transient connection failures up to the policy budget.
///
/// # Parameters
/// - `guest`: the per-run guest command context.
/// - `path`: the validated declared path to check.
/// - `policy`: the retry budget and delay.
/// - `env`: environment supplying `HOME` for a `~/` SSH identity.
///
/// # Returns
/// `Ok(())` when every cumulative component is clear. Returns the reason when
/// a component is a symbolic link or the check still failed after the attempt
/// budget.
///
/// # Errors
///
/// Returns a human-readable reason for a rejected path or an exhausted check.
pub(super) fn check<R: CommandRunner>(
    guest: &GuestDigest<'_, R>,
    path: &CollectPath,
    policy: CollectionPolicy,
    env: &(impl Env + ?Sized),
) -> Result<(), String> {
    let command = boundary_check_command(path);
    let max_attempts = policy.max_attempts.max(1);
    let mut last_error = String::from("the workspace boundary check did not run");
    for attempt in 1..=max_attempts {
        let outcome = classify(guest.run_bounded_workspace(&command, env), path);
        match outcome {
            BoundaryOutcome::Clear(identity) => {
                if let Some(reported) = identity.as_deref() {
                    guest
                        .record_root_identity(reported)
                        .map_err(|detail| root_changed_reason(path, &detail))?;
                }
                return Ok(());
            }
            BoundaryOutcome::Rejected(reason) => return Err(reason),
            BoundaryOutcome::Failed(reason) => last_error = reason,
        }
        if attempt < max_attempts {
            std::thread::sleep(policy.retry_delay);
        }
    }
    Err(last_error)
}

/// Builds the workspace shell command that tests each cumulative path
/// component for a symbolic link.
///
/// Each prefix is shell-escaped so names with spaces, quotes or wildcard
/// characters reach `test` as one literal operand. Exit status
/// [`SYMLINK_COMPONENT_STATUS`] reports the first symbolic link component.
fn boundary_check_command(path: &CollectPath) -> String {
    let prefixes = cumulative_prefixes(path);
    let mut operands = String::new();
    for prefix in prefixes {
        let escaped = escape(format!("./{prefix}").into());
        if !operands.is_empty() {
            operands.push(' ');
        }
        operands.push_str(escaped.as_ref());
    }
    format!(
        concat!(
            "for prefix in {operands}; do ",
            "if [ -L \"$prefix\" ]; then ",
            "printf 'mriya: symbolic link component: %s\\n' \"$prefix\" >&2; ",
            "exit {status}; fi; done; ",
            "identity=$(stat -L -c '%d:%i' /proc/self/fd/9) || exit 1; ",
            "printf '{marker}%s\\n' \"$identity\""
        ),
        operands = operands,
        status = SYMLINK_COMPONENT_STATUS,
        marker = ROOT_IDENTITY_MARKER,
    )
}

/// Returns each cumulative prefix of `path` in declaration order.
pub(super) fn cumulative_prefixes(path: &CollectPath) -> Vec<String> {
    let mut prefixes = Vec::new();
    let mut current = String::new();
    for component in path.as_str().split('/') {
        if !current.is_empty() {
            current.push('/');
        }
        current.push_str(component);
        prefixes.push(current.clone());
    }
    prefixes
}

/// Maps a boundary-check command result to its decision.
fn classify(result: Result<RemoteCommandOutput, SyncError>, path: &CollectPath) -> BoundaryOutcome {
    match result {
        Ok(output) if output.exit_code == Some(0) => match parse_root_identity(&output.stdout) {
            Ok(identity) => BoundaryOutcome::Clear(identity),
            Err(detail) => BoundaryOutcome::Failed(failure_detail_reason(path, &detail)),
        },
        Ok(output) if output.exit_code == Some(SYMLINK_COMPONENT_STATUS) => {
            BoundaryOutcome::Rejected(rejection_reason(path, output.stderr.trim()))
        }
        Ok(output) => BoundaryOutcome::Failed(failure_reason(path, &output)),
        Err(error) => BoundaryOutcome::Failed(check_error_reason(path, &error)),
    }
}

/// Parses the workspace root identity emitted by a successful boundary check.
///
/// An empty standard output is accepted as "not reported" for custom command
/// runners that simulate a successful boundary check without executing the
/// shell command; a real shell always prints the marker line after `stat`.
fn parse_root_identity(stdout: &str) -> Result<Option<String>, String> {
    let mut identity = None;
    for line in stdout.lines() {
        let Some(value) = line.strip_prefix(ROOT_IDENTITY_MARKER) else {
            continue;
        };
        if !is_root_identity(value) {
            return Err(format!(
                "the workspace boundary check reported a malformed root identity `{value}`"
            ));
        }
        identity = Some(value.to_owned());
    }
    Ok(identity)
}

/// Reports whether `value` has the `<dev>:<inode>` shape `stat` reports.
///
/// Both fields must be non-empty ASCII digits, so a malformed marker cannot
/// be confused with an identity or a plugin extension field.
fn is_root_identity(value: &str) -> bool {
    let Some((device, inode)) = value.split_once(':') else {
        return false;
    };
    let is_number = |part: &str| !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_digit());
    is_number(device) && is_number(inode) && !inode.contains(':')
}

/// Formats the rejection reason for a path that resolves through a symbolic
/// link or whose workspace root changed.
pub(super) fn rejection_reason(path: &CollectPath, detail: &str) -> String {
    if detail.contains("workspace root changed") {
        return root_changed_reason(path, detail);
    }
    if detail.is_empty() {
        format!("declared path `{path}` contains a symbolic link component")
    } else {
        format!("declared path `{path}` contains a symbolic link component: {detail}")
    }
}

/// Formats the rejection reason for a workspace root replaced by another
/// directory.
fn root_changed_reason(path: &CollectPath, detail: &str) -> String {
    if detail.is_empty() {
        format!("declared path `{path}` rejected because the workspace root changed")
    } else {
        format!("declared path `{path}` rejected because the workspace root changed: {detail}")
    }
}

/// Formats the failure reason for a malformed boundary-check identity report.
fn failure_detail_reason(path: &CollectPath, detail: &str) -> String {
    format!("the workspace boundary check for `{path}` failed: {detail}")
}

/// Formats the failure reason for a boundary check that exited unsuccessfully.
fn failure_reason(path: &CollectPath, output: &RemoteCommandOutput) -> String {
    let status = output
        .exit_code
        .map_or_else(|| String::from("unknown"), |code| code.to_string());
    let detail = output.stderr.trim();
    if detail.is_empty() {
        format!("the workspace boundary check for `{path}` failed with status {status}")
    } else {
        format!("the workspace boundary check for `{path}` failed with status {status}: {detail}")
    }
}

/// Formats the failure reason for a boundary check that could not run.
fn check_error_reason(path: &CollectPath, error: &SyncError) -> String {
    format!("the workspace boundary check for `{path}` failed: {error}")
}

#[cfg(test)]
#[path = "precheck_tests.rs"]
mod tests;
