//! Run-suite wrapper around the production SSH access request preparation.
//!
//! Kept apart from the shared fixtures so the `init` behaviour crate, which
//! also includes the shared module, does not report this run entry point as
//! dead code.

use mriya::ssh_access::{
    PreparedAccess,
    SshAccessError,
    prepare_run_request,
    prepare_run_request_with,
};

use crate::ssh_access_support::{ScenarioAccess, access_context_for, access_env, generate_failure};

/// Prepares a run request through the production request-preparation path.
///
/// # Errors
///
/// Returns the preparation, identity, or composition error the CLI would
/// report.
pub fn prepare_scenario_run(
    access: ScenarioAccess<'_>,
    request: &mut mriya::InstanceRequest,
) -> Result<PreparedAccess, SshAccessError> {
    let env = access_env(access.home);
    let context = access_context_for(&access, &env);
    if access.key_generation_fails {
        return prepare_run_request_with(context, request, generate_failure);
    }
    prepare_run_request(context, request)
}
