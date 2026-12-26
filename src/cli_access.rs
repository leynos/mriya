//! SSH access preparation shared by the CLI entry points.
//!
//! Both commands prepare the access route before any provider operation. The
//! preparation validates the configuration, generates an ephemeral key when
//! requested, and checks that a configured identity file is readable through
//! the injected environment. The gated wrappers then confirm the pre-allocation
//! project-key gate before the orchestrator runs, so the provider is queried
//! only after the local identity check and at most once per invocation.

use std::{fmt::Display, future::Future, io::Write};

use mockable::{DefaultEnv, Env};
use mriya::{
    ProjectKeyStatus,
    ssh_access::{self, AccessContext, PreparedAccess},
};

use crate::CliError;

/// Prepares an ephemeral SSH route, attaches the run request's user-data, and
/// confirms the project-key gate.
///
/// Preparation, including the identity-file check, runs before `status` is
/// called, so a missing identity file refuses without a provider query.
///
/// # Errors
///
/// Returns [`CliError::SshAccess`] when preparation, identity checking, or the
/// project-key gate refuses.
pub(crate) async fn prepare_gated_run_request<E, F, Fut, U>(
    context: AccessContext<'_, E>,
    request: &mut mriya::InstanceRequest,
    status: F,
) -> Result<PreparedAccess, CliError>
where
    E: Env + ?Sized,
    F: FnOnce() -> Fut,
    Fut: Future<Output = Result<ProjectKeyStatus, U>>,
    U: Display,
{
    ssh_access::prepare_gated_request(
        context,
        |ctx| ssh_access::prepare_run_request(ctx, request),
        status,
    )
    .await
    .map_err(CliError::from)
}

/// Prepares an ephemeral SSH route for `init` and confirms the project-key
/// gate.
///
/// Preparation, including the identity-file check, runs before `status` is
/// called, so a missing identity file refuses without a provider query.
///
/// # Errors
///
/// Returns [`CliError::SshAccess`] when preparation, identity checking, or the
/// project-key gate refuses.
pub(crate) async fn prepare_gated_init_request<E, F, Fut, U>(
    context: AccessContext<'_, E>,
    request: &mut mriya::InitRequest,
    status: F,
) -> Result<PreparedAccess, CliError>
where
    E: Env + ?Sized,
    F: FnOnce() -> Fut,
    Fut: Future<Output = Result<ProjectKeyStatus, U>>,
    U: Display,
{
    ssh_access::prepare_gated_request(
        context,
        |ctx| ssh_access::prepare_init_request(ctx, request),
        status,
    )
    .await
    .map_err(CliError::from)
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
