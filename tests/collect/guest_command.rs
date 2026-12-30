//! Guest command execution for the collection test double.
//!
//! The double runs guarded workspace commands from its fixed guest root
//! rather than the configured workspace path. Rewriting the guarded root,
//! per-run digest paths and `/tmp` redirects into the temporary guest tree
//! keeps a production guard visible to the test when the workspace root is
//! replaced by a symlink.

use std::process::Command;

use camino::Utf8Path;
use mriya::sync::{CommandOutput, SyncError};

use super::guest_tree::{
    guest_error,
    open_guest,
    rewrite_digest_paths,
    rewrite_workspace_root,
    shell_quote,
};

/// Paths and workspace mapping that redirect a guest command into its test tree.
pub(super) struct GuestCommandContext<'a> {
    /// Temporary guest root that the configured workspace maps into.
    pub(super) guest_root: &'a Utf8Path,
    /// Configured remote workspace path in the guarded command.
    pub(super) remote_path: &'a str,
    /// Workspace directory below the guest root.
    pub(super) workspace_root: &'a Utf8Path,
}

/// Runs `command` in the double's guest tree and captures its output.
///
/// The guest `tmp` directory is created before execution, the workspace
/// guard's root and digest paths are redirected into the temporary guest
/// tree, and the command runs through `sh -c` from the guest root.
pub(super) fn run_guest_command_with_prelude(
    context: &GuestCommandContext<'_>,
    command: &str,
    prelude: &str,
) -> CommandOutput {
    let GuestCommandContext {
        guest_root,
        remote_path,
        workspace_root,
    } = *context;
    if let Err(error) = ensure_guest_tmp(guest_root) {
        return CommandOutput {
            code: Some(1),
            stderr: error.to_string(),
            ..CommandOutput::default()
        };
    }
    let guest_tmp = format!("{}/tmp", guest_root.as_str());
    let redirected = rewrite_workspace_root(
        &rewrite_digest_paths(command, &guest_tmp),
        remote_path,
        workspace_root,
    );
    let script = format!(
        "{prelude}cd {} && {redirected}",
        shell_quote(guest_root.as_str())
    );
    match Command::new("sh").arg("-c").arg(script).output() {
        Ok(result) => CommandOutput {
            code: result.status.code(),
            stdout: String::from_utf8_lossy(&result.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&result.stderr).into_owned(),
            ..CommandOutput::default()
        },
        Err(error) => CommandOutput {
            code: Some(127),
            stderr: error.to_string(),
            ..CommandOutput::default()
        },
    }
}

/// Runs `command` in the double's guest tree with no prelude.
pub(super) fn run_guest_command(context: &GuestCommandContext<'_>, command: &str) -> CommandOutput {
    run_guest_command_with_prelude(context, command, "")
}

/// Ensures the guest `tmp` directory exists for digest listings.
fn ensure_guest_tmp(guest_root: &Utf8Path) -> Result<(), SyncError> {
    open_guest(guest_root)?
        .create_dir_all("tmp")
        .map_err(|error| guest_error(&error))
}
