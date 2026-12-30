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
//! uses a root-anchored `--files-from` traversal that does not follow
//! intermediate symlinks.

use mockable::Env;
use shell_escape::unix::escape;

use super::{guest::GuestDigest, report::CollectionPolicy, spec::CollectPath};
use crate::sync::{CommandRunner, RemoteCommandOutput, SyncError};

/// Exit status the guest boundary check uses when a component is a symlink.
pub(super) const SYMLINK_COMPONENT_STATUS: i32 = 42;

/// Outcome of one boundary-check command.
enum BoundaryOutcome {
    /// Every component of the declared path is not a symbolic link.
    Clear,
    /// A component is a symbolic link and the path must not be transferred.
    SymlinkComponent(String),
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
            BoundaryOutcome::Clear => return Ok(()),
            BoundaryOutcome::SymlinkComponent(reason) => return Err(reason),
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
            "exit {status}; fi; done"
        ),
        operands = operands,
        status = SYMLINK_COMPONENT_STATUS,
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
        Ok(output) if output.exit_code == Some(0) => BoundaryOutcome::Clear,
        Ok(output) if output.exit_code == Some(SYMLINK_COMPONENT_STATUS) => {
            BoundaryOutcome::SymlinkComponent(symlink_reason(path, output.stderr.trim()))
        }
        Ok(output) => BoundaryOutcome::Failed(failure_reason(path, &output)),
        Err(error) => BoundaryOutcome::Failed(check_error_reason(path, &error)),
    }
}

/// Formats the rejection reason for a path that resolves through a symbolic
/// link.
pub(super) fn rejection_reason(path: &CollectPath, detail: &str) -> String {
    symlink_reason(path, detail)
}

/// Formats the rejection reason for a path that resolves through a symbolic
/// link.
fn symlink_reason(path: &CollectPath, detail: &str) -> String {
    if detail.is_empty() {
        format!("declared path `{path}` contains a symbolic link component")
    } else {
        format!("declared path `{path}` contains a symbolic link component: {detail}")
    }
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
