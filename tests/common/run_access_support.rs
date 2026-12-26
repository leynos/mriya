//! Run-suite wrapper around the production SSH access request preparation.
//!
//! Kept apart from the shared fixtures so the `init` behaviour crate, which
//! also includes the shared module, does not report this run entry point as
//! dead code. The wrapper runs preparation, attachment, and the project-key
//! gate in the production order, so the missing-identity scenarios prove no
//! status query runs before the local refusal.

use mriya::{
    backend::Backend,
    ssh_access::{
        PreparedAccess,
        SshAccessError,
        prepare_gated_request,
        prepare_run_request,
        prepare_run_request_with,
    },
};

use crate::ssh_access_support::{ScenarioAccess, access_context_for, access_env, generate_failure};

/// Prepares a run request and runs the pre-allocation gate through the
/// production wiring.
///
/// # Errors
///
/// Returns the preparation, identity, composition, or gate refusal error the
/// CLI would report.
pub async fn prepare_gated_scenario_run<B: Backend>(
    access: ScenarioAccess<'_>,
    request: &mut mriya::InstanceRequest,
    backend: &B,
) -> Result<PreparedAccess, SshAccessError> {
    let env = access_env(access.home);
    let context = access_context_for(&access, &env);
    let project_id = request.project_id.clone();
    if access.key_generation_fails {
        return prepare_gated_request(
            context,
            |ctx| prepare_run_request_with(ctx, request, generate_failure),
            || backend.project_ssh_key_status(&project_id),
        )
        .await;
    }
    prepare_gated_request(
        context,
        |ctx| prepare_run_request(ctx, request),
        || backend.project_ssh_key_status(&project_id),
    )
    .await
}
