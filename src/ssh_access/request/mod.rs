//! Wiring of prepared SSH access into the `run` and `init` requests.
//!
//! Both CLI workflows must prepare the access route before any billable
//! operation and attach the result to their request: `run` composes the key
//! script with operator user-data, while `init` gives the formatter helper the
//! key script alone. Keeping this wiring here, rather than inside the binary,
//! lets the behavioural scenarios drive the same production function and fail
//! if either attachment step is ever dropped.

use std::{fmt::Display, future::Future};

use camino::Utf8Path;
use mockable::Env;

use super::{
    EphemeralKey,
    PreparedAccess,
    SshAccessError,
    check_identity_file,
    check_project_keys,
    prepare_with,
};
use crate::{
    backend::{InstanceRequest, ProjectKeyStatus},
    init::InitRequest,
    sync::SyncConfig,
};

/// Local inputs shared by every SSH access preparation.
///
/// Grouping the configuration, environment, and workspace keeps the
/// preparation and wiring entry points to a small argument list while making
/// the three inputs explicit at every call site.
pub struct AccessContext<'a, E: Env + ?Sized> {
    /// Sync configuration selecting the access route.
    pub config: &'a SyncConfig,
    /// Environment used to expand a leading `~/` identity path.
    pub env: &'a E,
    /// Synchronized workspace outside which the ephemeral key directory is
    /// created.
    pub workspace: &'a Utf8Path,
}

impl<E: Env + ?Sized> Clone for AccessContext<'_, E> {
    fn clone(&self) -> Self { *self }
}

impl<E: Env + ?Sized> Copy for AccessContext<'_, E> {}

/// Prepares the SSH access route and checks its local prerequisites.
///
/// Preparation runs first, so an invalid combination such as `ssh_access =
/// ephemeral` with `ssh_identity_file` is reported as the configuration
/// conflict. The ephemeral key directory is created outside the synchronized
/// workspace, and a configured identity file is then checked for readability
/// through `env`, expanding a leading `~/` exactly as SSH and rsync do.
///
/// # Errors
///
/// Returns [`SshAccessError::InvalidConfig`] or the preparation variants when
/// the route cannot be prepared, and [`SshAccessError::IdentityFile`] when a
/// configured identity file is missing or unreadable.
///
/// # Examples
///
/// ```no_run
/// use camino::Utf8Path;
/// use mriya::{
///     ssh_access::{AccessContext, prepare_access},
///     sync::SyncConfig,
/// };
///
/// let config = SyncConfig::load_without_cli_args()?;
/// let env = mockable::DefaultEnv;
/// let context = AccessContext {
///     config: &config,
///     env: &env,
///     workspace: Utf8Path::new("."),
/// };
/// let prepared = prepare_access(context)?;
/// prepared.close()?;
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
pub fn prepare_access<E: Env + ?Sized>(
    context: AccessContext<'_, E>,
) -> Result<PreparedAccess, SshAccessError> {
    let workspace = context.workspace;
    prepare_access_with(context, |comment| {
        EphemeralKey::generate(comment, workspace)
    })
}

/// Prepares the SSH access route with an injected key generator.
///
/// Split from [`prepare_access`] so a test can exercise a generation failure
/// without depending on the operating system's random source.
///
/// # Errors
///
/// Returns the same failures as [`prepare_access`], plus whatever `generate`
/// returns.
pub fn prepare_access_with<E: Env + ?Sized>(
    context: AccessContext<'_, E>,
    generate: impl FnOnce(&str) -> Result<EphemeralKey, SshAccessError>,
) -> Result<PreparedAccess, SshAccessError> {
    let prepared = prepare_with(context.config, generate)?;
    check_identity_file(context.config, context.env)?;
    Ok(prepared)
}

/// Prepares the SSH access route and attaches its key script to a run request.
///
/// In `ephemeral` mode the key script is sent alone when the request has no
/// user-data and wrapped in a `multipart/mixed` document with the operator's
/// payload otherwise. Other modes leave the request untouched. A composition
/// failure drops the prepared key, removing its temporary directory, before
/// returning the error.
///
/// # Errors
///
/// Returns the preparation failures of [`prepare_access`] and
/// [`SshAccessError::UserDataComposition`] when the request's user-data cannot
/// be combined with the key script.
pub fn prepare_run_request<E: Env + ?Sized>(
    context: AccessContext<'_, E>,
    request: &mut InstanceRequest,
) -> Result<PreparedAccess, SshAccessError> {
    let workspace = context.workspace;
    prepare_run_request_with(context, request, |comment| {
        EphemeralKey::generate(comment, workspace)
    })
}

/// Prepares the SSH access route for a run request with an injected generator.
///
/// # Errors
///
/// Returns the failures described by [`prepare_run_request`], plus whatever
/// `generate` returns.
pub fn prepare_run_request_with<E: Env + ?Sized>(
    context: AccessContext<'_, E>,
    request: &mut InstanceRequest,
    generate: impl FnOnce(&str) -> Result<EphemeralKey, SshAccessError>,
) -> Result<PreparedAccess, SshAccessError> {
    let prepared = prepare_access_with(context, generate)?;
    prepared.apply_run_user_data(request)?;
    Ok(prepared)
}

/// Prepares the SSH access route and attaches the helper payload to an init
/// request.
///
/// The helper receives the key-installation script alone: caller user-data is
/// never forwarded to the formatter helper.
///
/// # Errors
///
/// Returns the preparation failures of [`prepare_access`].
pub fn prepare_init_request<E: Env + ?Sized>(
    context: AccessContext<'_, E>,
    request: &mut InitRequest,
) -> Result<PreparedAccess, SshAccessError> {
    let workspace = context.workspace;
    prepare_init_request_with(context, request, |comment| {
        EphemeralKey::generate(comment, workspace)
    })
}

/// Prepares the SSH access route for an init request with an injected
/// generator.
///
/// # Errors
///
/// Returns the failures described by [`prepare_init_request`], plus whatever
/// `generate` returns.
pub fn prepare_init_request_with<E: Env + ?Sized>(
    context: AccessContext<'_, E>,
    request: &mut InitRequest,
    generate: impl FnOnce(&str) -> Result<EphemeralKey, SshAccessError>,
) -> Result<PreparedAccess, SshAccessError> {
    let prepared = prepare_access_with(context, generate)?;
    request.helper_user_data = prepared.helper_user_data();
    Ok(prepared)
}

/// Prepares a run request and confirms the pre-allocation project-key gate.
///
/// Preparation, including the identity-file check, runs before `status` is
/// called, so a missing identity file is refused with
/// [`SshAccessError::IdentityFile`] and no provider query. The gate then runs
/// only in `project-key` mode; `ephemeral` and `external` never call `status`.
/// A gate refusal drops the prepared access, removing any generated key
/// directory.
///
/// # Errors
///
/// Returns the preparation failures of [`prepare_run_request`] and
/// [`SshAccessError::Refused`] when the project-key gate refuses.
pub async fn prepare_gated_run_request<E, F, Fut, U>(
    context: AccessContext<'_, E>,
    request: &mut InstanceRequest,
    status: F,
) -> Result<PreparedAccess, SshAccessError>
where
    E: Env + ?Sized,
    F: FnOnce() -> Fut,
    Fut: Future<Output = Result<ProjectKeyStatus, U>>,
    U: Display,
{
    let prepared = prepare_run_request(context, request)?;
    confirm_gate(context.config, status).await?;
    Ok(prepared)
}

/// Prepares a gated run request with an injected key generator.
///
/// # Errors
///
/// Returns the failures of [`prepare_gated_run_request`], plus whatever
/// `generate` returns.
pub async fn prepare_gated_run_request_with<E, F, Fut, U>(
    context: AccessContext<'_, E>,
    request: &mut InstanceRequest,
    status: F,
    generate: impl FnOnce(&str) -> Result<EphemeralKey, SshAccessError>,
) -> Result<PreparedAccess, SshAccessError>
where
    E: Env + ?Sized,
    F: FnOnce() -> Fut,
    Fut: Future<Output = Result<ProjectKeyStatus, U>>,
    U: Display,
{
    let prepared = prepare_run_request_with(context, request, generate)?;
    confirm_gate(context.config, status).await?;
    Ok(prepared)
}

/// Prepares an init request and confirms the pre-allocation project-key gate.
///
/// Preparation, including the identity-file check, runs before `status` is
/// called. The helper payload is set only when the route passes the gate.
///
/// # Errors
///
/// Returns the preparation failures of [`prepare_init_request`] and
/// [`SshAccessError::Refused`] when the project-key gate refuses.
pub async fn prepare_gated_init_request<E, F, Fut, U>(
    context: AccessContext<'_, E>,
    request: &mut InitRequest,
    status: F,
) -> Result<PreparedAccess, SshAccessError>
where
    E: Env + ?Sized,
    F: FnOnce() -> Fut,
    Fut: Future<Output = Result<ProjectKeyStatus, U>>,
    U: Display,
{
    let prepared = prepare_init_request(context, request)?;
    confirm_gate(context.config, status).await?;
    Ok(prepared)
}

/// Prepares a gated init request with an injected key generator.
///
/// # Errors
///
/// Returns the failures of [`prepare_gated_init_request`], plus whatever
/// `generate` returns.
pub async fn prepare_gated_init_request_with<E, F, Fut, U>(
    context: AccessContext<'_, E>,
    request: &mut InitRequest,
    status: F,
    generate: impl FnOnce(&str) -> Result<EphemeralKey, SshAccessError>,
) -> Result<PreparedAccess, SshAccessError>
where
    E: Env + ?Sized,
    F: FnOnce() -> Fut,
    Fut: Future<Output = Result<ProjectKeyStatus, U>>,
    U: Display,
{
    let prepared = prepare_init_request_with(context, request, generate)?;
    confirm_gate(context.config, status).await?;
    Ok(prepared)
}

/// Runs the project-key gate for `config` through `status`.
async fn confirm_gate<F, Fut, U>(config: &SyncConfig, status: F) -> Result<(), SshAccessError>
where
    F: FnOnce() -> Fut,
    Fut: Future<Output = Result<ProjectKeyStatus, U>>,
    U: Display,
{
    check_project_keys(config.ssh_access.mode(), status)
        .await
        .map_err(SshAccessError::Refused)
}

#[cfg(test)]
mod tests;
