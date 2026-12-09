//! Assertion steps that inspect a run's teardown outcome.
//!
//! These live apart from the core workflow steps because they assert what the
//! provisioned scope did after work resolved: exactly one destroy, the handle
//! it consumed, and the remote status a teardown failure preserved.

use rstest_bdd_macros::{given, then};

use super::{
    bdd_steps::{StepError, assert_failure_contains, context},
    test_helpers::{RunContextResult, RunResult},
};

#[given("cache detachment fails")]
fn cache_detachment_fails(
    run_context_result: RunContextResult,
) -> Result<RunContextResult, StepError> {
    let run_context = run_context_result?;
    run_context.backend.fail_on_detach();
    Ok(Ok(run_context))
}

#[then("the instance is destroyed exactly once")]
fn instance_destroyed(run_context_result: &RunContextResult) -> Result<(), StepError> {
    let run_context = context(run_context_result)?;
    if run_context.backend.destroy_calls() != 1 {
        return Err(StepError::Assertion(format!(
            "backend.destroy should be invoked exactly once, got {}",
            run_context.backend.destroy_calls()
        )));
    }
    let destroyed = run_context.backend.destroyed_ids();
    if destroyed == ["scripted-id"] {
        Ok(())
    } else {
        Err(StepError::Assertion(format!(
            "teardown must consume the created handle, got {destroyed:?}"
        )))
    }
}

#[then("the run error reports that the instance was retained")]
fn run_error_reports_retention(run_context_result: &RunContextResult) -> Result<(), StepError> {
    let run_context = context(run_context_result)?;
    assert_failure_contains(run_context, "retained")
}

#[then("the instance is retained")]
fn instance_retained(run_context_result: &RunContextResult) -> Result<(), StepError> {
    let run_context = context(run_context_result)?;
    if run_context.backend.destroy_calls() != 0 {
        return Err(StepError::Assertion(format!(
            "the instance must be retained, got {} destroy calls",
            run_context.backend.destroy_calls()
        )));
    }
    let events = run_context.backend.events();
    if events == ["detach_volume"] {
        Ok(())
    } else {
        Err(StepError::Assertion(format!(
            "expected only a failed detach, got {events:?}"
        )))
    }
}

#[then("the preserved remote exit code is \"{code}\"")]
fn preserved_remote_exit_code(
    run_context_result: &RunContextResult,
    code: i32,
) -> Result<(), StepError> {
    let run_context = context(run_context_result)?;
    let Some(RunResult::Failure(failure)) = &run_context.outcome else {
        return Err(StepError::Assertion(String::from(
            "expected a teardown failure",
        )));
    };
    if failure.exit_code == Some(code) {
        Ok(())
    } else {
        Err(StepError::Assertion(format!(
            "expected the preserved status {code}, got {:?}: {}",
            failure.exit_code, failure.message
        )))
    }
}

#[then("the teardown error reports a missing remote exit status")]
fn teardown_reports_missing_status(run_context_result: &RunContextResult) -> Result<(), StepError> {
    let run_context = context(run_context_result)?;
    let Some(RunResult::Failure(failure)) = &run_context.outcome else {
        return Err(StepError::Assertion(String::from(
            "expected a teardown failure",
        )));
    };
    if failure.exit_code.is_none()
        && failure
            .message
            .contains("terminated without an exit status")
    {
        Ok(())
    } else {
        Err(StepError::Assertion(format!(
            "expected a missing-status note, got {:?}: {}",
            failure.exit_code, failure.message
        )))
    }
}
