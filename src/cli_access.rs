//! SSH access preparation shared by the CLI entry points.
//!
//! Both commands prepare the access route before any provider operation. The
//! preparation validates the configuration, generates an ephemeral key when
//! requested, and then checks that a configured identity file is readable
//! through the injected environment.

use std::io::Write;

use mockable::{DefaultEnv, Env};
use mriya::ssh_access::{self, AccessContext, PreparedAccess};

use crate::CliError;

/// Prepares an ephemeral SSH route and attaches its key script to a run
/// request.
///
/// This is the production `mriya run` sequence: preparation, identity check,
/// and composition land on the request before the syncer or backend is used.
///
/// # Errors
///
/// Returns [`CliError::SshAccess`] when preparation, identity checking, or
/// user-data composition fails.
pub(crate) fn prepare_run_request(
    context: AccessContext<'_, impl Env>,
    request: &mut mriya::InstanceRequest,
) -> Result<PreparedAccess, CliError> {
    ssh_access::prepare_run_request(context, request).map_err(CliError::from)
}

/// Prepares an ephemeral SSH route and attaches the key script as the `init`
/// helper payload.
///
/// The helper receives the key script alone; caller user-data is untouched.
///
/// # Errors
///
/// Returns [`CliError::SshAccess`] when preparation or identity checking
/// fails.
pub(crate) fn prepare_init_request(
    context: AccessContext<'_, impl Env>,
    request: &mut mriya::InitRequest,
) -> Result<PreparedAccess, CliError> {
    ssh_access::prepare_init_request(context, request).map_err(CliError::from)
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
