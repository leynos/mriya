//! Steps that prepare and assert a run's teardown outcome.
//!
//! These live apart from the core workflow steps because they set up and
//! assert what the provisioned scope did after work resolved: exactly one
//! destroy, the handle it consumed, and the remote status a teardown failure
//! preserved.

use rstest_bdd_macros::{given, then};

use super::{
    bdd_steps::{StepError, assert_failure_contains, context},
    test_doubles::ScriptedBackend,
    test_helpers::{RunContextResult, RunFailure, RunResult},
};

#[given("cache detachment fails")]
fn cache_detachment_fails(
    run_context_result: RunContextResult,
) -> Result<RunContextResult, StepError> {
    let run_context = run_context_result?;
    run_context.backend.fail_on_detach();
    Ok(Ok(run_context))
}

#[given("the backend readiness wait fails")]
fn backend_readiness_fails(
    run_context_result: RunContextResult,
) -> Result<RunContextResult, StepError> {
    let run_context = run_context_result?;
    run_context.backend.fail_on_wait();
    Ok(Ok(run_context))
}

#[given("the remote command terminates without an exit status")]
fn remote_command_terminates_without_status(
    run_context_result: RunContextResult,
) -> Result<RunContextResult, StepError> {
    let run_context = run_context_result?;
    // The rsync precedes the workload and still succeeds; the workload's SSH
    // call then loses its completion record, which is a transport failure
    // rather than a verified workload result.
    run_context.runner.push_success();
    run_context.runner.push_output(None, "", "");
    Ok(Ok(run_context))
}

/// Asserts a property of the scripted backend, naming the expectation.
///
/// The failure report includes the observed destroy count and events, so a
/// scenario that reaches the wrong teardown path is diagnosable from the step
/// output alone.
fn assert_backend(
    run_context_result: &RunContextResult,
    expected: &str,
    check: impl FnOnce(&ScriptedBackend) -> bool,
) -> Result<(), StepError> {
    let run_context = context(run_context_result)?;
    if check(&run_context.backend) {
        Ok(())
    } else {
        Err(StepError::Assertion(format!(
            "expected {expected}; destroy calls: {}, events: {:?}",
            run_context.backend.destroy_calls(),
            run_context.backend.events()
        )))
    }
}

/// Asserts a property of the recorded failure, naming the expectation.
fn assert_failure(
    run_context_result: &RunContextResult,
    expected: &str,
    check: impl FnOnce(&RunFailure) -> bool,
) -> Result<(), StepError> {
    let run_context = context(run_context_result)?;
    let Some(RunResult::Failure(failure)) = &run_context.outcome else {
        return Err(StepError::Assertion(String::from("expected a run failure")));
    };
    if check(failure) {
        Ok(())
    } else {
        Err(StepError::Assertion(format!(
            "expected {expected}, got status {:?}: {}",
            failure.exit_code, failure.message
        )))
    }
}

#[then("the instance is destroyed exactly once")]
fn instance_destroyed(run_context_result: &RunContextResult) -> Result<(), StepError> {
    assert_backend(
        run_context_result,
        "one destroy with the created handle",
        |backend| backend.destroy_calls() == 1 && backend.destroyed_ids() == ["scripted-id"],
    )
}

#[then("the instance destroy was attempted exactly once")]
fn instance_destroy_attempted(run_context_result: &RunContextResult) -> Result<(), StepError> {
    assert_backend(
        run_context_result,
        "one failed destroy attempt with the created handle",
        |backend| {
            backend.destroy_calls() == 1
                && backend.destroyed_ids() == ["scripted-id"]
                && backend.successful_destroy_calls() == 0
        },
    )
}

#[then("the failed server is reported as residual")]
fn failed_server_reported_as_residual(
    run_context_result: &RunContextResult,
) -> Result<(), StepError> {
    assert_failure(
        run_context_result,
        "residual server scripted-id",
        |failure| failure.message.contains("server scripted-id@test-zone"),
    )
}

#[then("the run error reports sync status \"{code}\"")]
fn run_error_reports_sync_status(
    run_context_result: &RunContextResult,
    code: i32,
) -> Result<(), StepError> {
    let run_context = context(run_context_result)?;
    assert_failure_contains(run_context, &format!("status {code}"))
}

#[then("the run error reports that the instance was retained")]
fn run_error_reports_retention(run_context_result: &RunContextResult) -> Result<(), StepError> {
    let run_context = context(run_context_result)?;
    assert_failure_contains(run_context, "retained")
}

#[then("the instance is retained")]
fn instance_retained(run_context_result: &RunContextResult) -> Result<(), StepError> {
    assert_backend(
        run_context_result,
        "a retained instance after a failed detach",
        |backend| backend.destroy_calls() == 0 && backend.events() == ["detach_volume"],
    )
}

#[then("the preserved remote exit code is \"{code}\"")]
fn preserved_remote_exit_code(
    run_context_result: &RunContextResult,
    code: i32,
) -> Result<(), StepError> {
    assert_failure(
        run_context_result,
        &format!("the preserved status {code}"),
        |failure| failure.exit_code == Some(code),
    )
}

#[then("the failure reports a workload transport failure")]
fn failure_reports_transport(run_context_result: &RunContextResult) -> Result<(), StepError> {
    assert_failure(
        run_context_result,
        "a workload transport failure without a verified status",
        |failure| {
            failure.exit_code.is_none()
                && failure.message.contains("remote workload transport failed")
        },
    )
}
