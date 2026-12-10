//! Given steps for provisioning failures in the init workflow.

use rstest_bdd_macros::given;

use super::{bdd_steps::StepError, test_helpers::InitContextResult};

#[given("instance provisioning fails")]
fn instance_provisioning_fails(
    init_context_result: InitContextResult,
) -> Result<InitContextResult, StepError> {
    let init_context = init_context_result?;
    init_context.backend.fail_provision();
    Ok(Ok(init_context))
}

#[given("instance provisioning fails with a possibly attached cache")]
fn instance_provisioning_fails_with_attached_cache(
    init_context_result: InitContextResult,
) -> Result<InitContextResult, StepError> {
    let init_context = init_context_result?;
    init_context.backend.fail_provision_retained();
    Ok(Ok(init_context))
}
