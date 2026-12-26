//! Init-suite wrapper around the production SSH access request preparation.
//!
//! Kept apart from the shared fixtures so the `run` behaviour crate, which
//! also includes the shared module, does not report this init entry point as
//! dead code. The wrapper runs preparation, helper attachment, and the
//! project-key gate in the production order.

use mriya::{
    backend::Backend,
    ssh_access::{
        PreparedAccess,
        SshAccessError,
        prepare_gated_request,
        prepare_init_request,
        prepare_init_request_with,
    },
};

use crate::ssh_access_support::{ScenarioAccess, access_context_for, access_env, generate_failure};

/// Prepares an init request and runs the pre-allocation gate through the
/// production wiring.
///
/// # Errors
///
/// Returns the preparation, identity, or gate refusal error the CLI would
/// report.
pub async fn prepare_gated_scenario_init<B: Backend>(
    access: ScenarioAccess<'_>,
    request: &mut mriya::InitRequest,
    backend: &B,
) -> Result<PreparedAccess, SshAccessError> {
    let env = access_env(access.home);
    let context = access_context_for(&access, &env);
    let project_id = request.instance_request.project_id.clone();
    if access.key_generation_fails {
        return prepare_gated_request(
            context,
            |ctx| prepare_init_request_with(ctx, request, generate_failure),
            || backend.project_ssh_key_status(&project_id),
        )
        .await;
    }
    prepare_gated_request(
        context,
        |ctx| prepare_init_request(ctx, request),
        || backend.project_ssh_key_status(&project_id),
    )
    .await
}
