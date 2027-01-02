//! Failure and cancellation steps for the comparison scenarios.

use rstest_bdd_macros::{given, then};

use super::{
    bdd_steps::context,
    test_helpers::{CompareContextResult, StepError},
};

#[given("the comparison backend fails during creation")]
fn fail_creation(
    compare_context_result: CompareContextResult,
) -> Result<CompareContextResult, StepError> {
    let run = compare_context_result?;
    run.backend.fail_on_create();
    Ok(Ok(run))
}

#[given("the comparison is cancelled during preparation")]
fn cancel_during_preparation(
    compare_context_result: CompareContextResult,
) -> Result<CompareContextResult, StepError> {
    let mut run = compare_context_result?;
    run.cancel_on_directory = true;
    Ok(Ok(run))
}

#[then("no workload invocation ran")]
fn no_workload(compare_context_result: &CompareContextResult) -> Result<(), StepError> {
    let run = context(compare_context_result)?;
    if run.runner.workload_count() == 0 {
        Ok(())
    } else {
        Err(StepError::Assertion(format!(
            "expected no workload invocation, got {}",
            run.runner.workload_count()
        )))
    }
}
