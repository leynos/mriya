//! SSH access preparation shared by the CLI entry points.
//!
//! Both commands prepare the access route before any provider operation. The
//! preparation validates the configuration, generates an ephemeral key when
//! requested, and then checks that a configured identity file is readable
//! through the injected environment.

use std::io::Write;

use camino::Utf8Path;
use mockable::{DefaultEnv, Env};
use mriya::{
    ssh_access::{self, PreparedAccess},
    sync::SyncConfig,
};

use crate::CliError;

/// Checks the configured SSH access route before any billable operation.
///
/// Preparation runs first so an invalid combination such as `ssh_access =
/// ephemeral` with `ssh_identity_file` is reported as the configuration
/// conflict. The ephemeral key directory is created outside `workspace`, the
/// synchronized source tree, so rsync cannot copy the private key. A
/// configured identity file is then checked for readability through `env`,
/// expanding a leading `~/` exactly as SSH and rsync do.
///
/// # Errors
///
/// Returns [`CliError::SshAccess`] when preparation fails, the configuration
/// is invalid, or the identity file is missing or unreadable.
pub(crate) fn prepare_access(
    config: &SyncConfig,
    env: &(impl Env + ?Sized),
    workspace: &Utf8Path,
) -> Result<PreparedAccess, CliError> {
    let prepared = ssh_access::prepare(config, workspace).map_err(CliError::SshAccess)?;
    ssh_access::check_identity_file(config, env).map_err(CliError::SshAccess)?;
    Ok(prepared)
}

/// Removes the ephemeral key after a workflow completes and warns on failure.
///
/// Removal failure is a warning rather than a replacement for the workflow's
/// own result: the private directory is still dropped and retried, and the
/// operator is told to remove any remainder by hand.
pub(crate) fn close_access(prepared: PreparedAccess, stderr: &mut impl Write) {
    if let Err(error) = prepared.close() {
        writeln!(stderr, "warning: {error}").ok();
    }
}

/// Returns the production environment used for identity expansion.
pub(crate) const fn default_env() -> DefaultEnv { DefaultEnv }
