//! Init-suite wrapper around the production SSH access request preparation.
//!
//! Kept apart from the shared fixtures so the `run` behaviour crate, which
//! also includes the shared module, does not report this init entry point as
//! dead code.

use mriya::ssh_access::{
    PreparedAccess,
    SshAccessError,
    prepare_init_request,
    prepare_init_request_with,
};

use crate::ssh_access_support::{ScenarioAccess, access_context_for, access_env, generate_failure};

/// Prepares an init request through the production request-preparation path.
///
/// # Errors
///
/// Returns the preparation or identity error the CLI would report.
pub fn prepare_scenario_init(
    access: ScenarioAccess<'_>,
    request: &mut mriya::InitRequest,
) -> Result<PreparedAccess, SshAccessError> {
    let env = access_env(access.home);
    let context = access_context_for(&access, &env);
    if access.key_generation_fails {
        return prepare_init_request_with(context, request, generate_failure);
    }
    prepare_init_request(context, request)
}
