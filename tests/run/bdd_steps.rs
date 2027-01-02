//! BDD step definitions for the `mriya run` workflow.
//!
//! This module contains the core step definitions. Cache-related steps are
//! in the `cache_steps` submodule.

use std::time::Duration;

use mriya::{
    AllocationScope,
    CancelHandle,
    Cancellation,
    ResourceLedger,
    RunGate,
    RunInputs,
    RunOrchestrator,
    sync::{RemoteCommandOutput, SyncError, Syncer},
    test_support::ScriptedRunner,
};
use rstest_bdd_macros::{given, then, when};
use tokio::runtime::Runtime;

use super::{
    test_doubles::{ScriptedBackend, ScriptedBackendError},
    test_helpers::{
        RunContext,
        RunContextResult,
        RunFailure,
        RunFailureKind,
        RunResult,
        RunTestError,
    },
};

#[derive(Debug, thiserror::Error)]
pub enum StepError {
    #[error(transparent)]
    Setup(#[from] RunTestError),
    #[error("assertion failed: {0}")]
    Assertion(String),
}

/// Borrows the run context from a fixture result, reporting a setup failure
/// as a step error so `then` steps fail with the original cause.
pub fn context(run_context_result: &RunContextResult) -> Result<&RunContext, StepError> {
    run_context_result
        .as_ref()
        .map_err(|err| StepError::Assertion(err.to_string()))
}

#[given("a ready backend and sync pipeline")]
fn ready_backend(run_context_result: RunContextResult) -> Result<RunContextResult, StepError> {
    let run_context = run_context_result?;
    Ok(Ok(run_context))
}

#[given("the scripted runner returns exit code \"{code}\"")]
fn scripted_exit(
    run_context_result: RunContextResult,
    code: i32,
) -> Result<RunContextResult, StepError> {
    let run_context = run_context_result?;
    run_context.runner.push_success();
    run_context.runner.push_exit_code(code);
    Ok(Ok(run_context))
}

#[given("sync fails with status \"{code}\"")]
fn scripted_sync_failure(
    run_context_result: RunContextResult,
    code: i32,
) -> Result<RunContextResult, StepError> {
    let run_context = run_context_result?;
    run_context.runner.push_failure(code);
    Ok(Ok(run_context))
}

#[given("a backend that fails during teardown")]
fn backend_fails_teardown(
    run_context_result: RunContextResult,
) -> Result<RunContextResult, StepError> {
    let run_context = run_context_result?;
    run_context.backend.fail_on_destroy();
    Ok(Ok(run_context))
}

#[given("a volume ID \"{volume_id}\" is configured")]
fn volume_id_configured(
    run_context_result: RunContextResult,
    volume_id: String,
) -> Result<RunContextResult, StepError> {
    let mut run_context = run_context_result?;
    run_context.request.volume_id = Some(volume_id.trim().to_owned());
    Ok(Ok(run_context))
}

#[given("cloud-init user data is configured")]
fn cloud_init_configured(
    run_context_result: RunContextResult,
) -> Result<RunContextResult, StepError> {
    let mut run_context = run_context_result?;
    run_context.request.cloud_init_user_data = Some(String::from("cloud-init-user-data"));
    Ok(Ok(run_context))
}

#[given("the rsync step succeeds")]
fn rsync_succeeds(run_context_result: RunContextResult) -> Result<RunContextResult, StepError> {
    let run_context = run_context_result?;
    run_context.runner.push_success();
    Ok(Ok(run_context))
}

#[given("cloud-init is already finished")]
fn cloud_init_already_finished(
    run_context_result: RunContextResult,
) -> Result<RunContextResult, StepError> {
    let run_context = run_context_result?;
    run_context.runner.push_success();
    Ok(Ok(run_context))
}

#[given("cloud-init check fails")]
fn cloud_init_check_fails(
    run_context_result: RunContextResult,
) -> Result<RunContextResult, StepError> {
    let run_context = run_context_result?;
    let ssh_bin = run_context.sync_config.ssh_bin.clone();
    // Queue the failure rather than arming it for the next call: the
    // readiness probe and the rsync run first, and this failure must land on
    // the cloud-init check that follows them.
    run_context.runner.push_error(SyncError::Spawn {
        program: ssh_bin,
        message: String::from("simulated cloud-init readiness check failure"),
    });
    Ok(Ok(run_context))
}

#[given("cloud-init provisioning times out")]
fn cloud_init_times_out(
    run_context_result: RunContextResult,
) -> Result<RunContextResult, StepError> {
    let mut run_context = run_context_result?;
    let poll_interval = Duration::from_millis(1);
    let wait_timeout = Duration::from_millis(5);
    run_context.cloud_init_poll_interval_override = Some(poll_interval);
    run_context.cloud_init_wait_timeout_override = Some(wait_timeout);

    // Ensure enough stubbed responses are queued so the wait loop times out
    // deterministically instead of failing early due to a missing response.
    const ATTEMPT_MARGIN: u128 = 16;
    let poll_nanos = poll_interval.as_nanos().max(1);
    let min_attempts = wait_timeout.as_nanos().div_ceil(poll_nanos);
    let attempt_budget_nanos = min_attempts.saturating_add(ATTEMPT_MARGIN);
    let attempt_budget = attempt_budget_nanos.min(usize::MAX as u128) as usize;
    for _ in 0..attempt_budget {
        run_context.runner.push_exit_code(1);
    }
    Ok(Ok(run_context))
}

#[given("the remote command returns exit code \"{code}\"")]
fn remote_command_exit_code(
    run_context_result: RunContextResult,
    code: i32,
) -> Result<RunContextResult, StepError> {
    let run_context = run_context_result?;
    run_context.runner.push_exit_code(code);
    Ok(Ok(run_context))
}

#[when("I orchestrate a remote run for \"{command}\"")]
fn outcome(
    run_context_result: RunContextResult,
    command: String,
) -> Result<RunContextResult, StepError> {
    let runtime = Runtime::new().map_err(|err| StepError::Assertion(err.to_string()))?;
    let run_context = run_context_result?;
    let orchestrator = orchestrator_for(&run_context)?;
    let request = run_context.request.clone();
    let source = run_context.source.clone();
    let requested_command = command.clone();
    let ledger = ResourceLedger::in_memory(AllocationScope::new(
        request.zone.clone(),
        request.project_id.clone(),
    ));
    let cancellation = Cancellation::never();
    let result = runtime.block_on(async {
        orchestrator
            .execute_inputs(&RunInputs {
                request: &request,
                ledger: &ledger,
                source: (&source).into(),
                remote_command: command.as_str(),
                cancellation: &cancellation,
                staged: false,
            })
            .await
    });

    let outcome = run_result(result);
    Ok(Ok(run_context.after_run(outcome, &requested_command, None)))
}

/// Builds an orchestrator over the context's scripted doubles.
fn orchestrator_for(
    run_context: &RunContext,
) -> Result<RunOrchestrator<ScriptedBackend, ScriptedRunner>, StepError> {
    let syncer = Syncer::new(run_context.sync_config.clone(), run_context.runner.clone())
        .map_err(RunTestError::from)
        .map_err(StepError::from)?;
    let mut orchestrator: RunOrchestrator<ScriptedBackend, ScriptedRunner> =
        RunOrchestrator::new(run_context.backend.clone(), syncer);
    if run_context.cancel_on_ready {
        let (handle, cancellation) = CancelHandle::channel(mriya::sync::kill_active_children);
        run_context.backend.cancel_on_ready(handle);
        orchestrator = orchestrator.with_gate(RunGate::new(None, Some(cancellation)));
    }
    if let Some(interval) = run_context.cloud_init_poll_interval_override {
        orchestrator = orchestrator.with_cloud_init_poll_interval(interval);
    }
    if let Some(timeout) = run_context.cloud_init_wait_timeout_override {
        orchestrator = orchestrator.with_cloud_init_wait_timeout(timeout);
    }
    if let Some(readiness) = run_context.access_readiness {
        orchestrator = orchestrator.with_ssh_readiness_policy(readiness);
    }
    Ok(orchestrator)
}

/// Reduces the orchestrator's outcome to the value a scenario asserts on.
fn run_result(
    result: Result<RemoteCommandOutput, mriya::RunError<ScriptedBackendError>>,
) -> RunResult {
    match result {
        Ok(output) => RunResult::Success(output),
        Err(err) => RunResult::Failure(RunFailure {
            kind: run_failure_kind(&err),
            message: mriya::presentation::run::render_run_error(&err),
            exit_code: err.exit_code(),
        }),
    }
}

/// Maps a run error to the scenario-level failure kind.
fn run_failure_kind(err: &mriya::RunError<ScriptedBackendError>) -> RunFailureKind {
    if let mriya::RunError::Cleanup { failure } = err {
        // Cleanup keeps the primary failure inside its report. A scenario
        // that failed at a specific step still names that step, while a run
        // that only failed to clean up reports `Cleanup`.
        if let Some(primary) = failure.primary.as_deref() {
            return run_failure_kind(primary);
        }
        return RunFailureKind::Cleanup;
    }
    match err {
        mriya::RunError::Provision(_) => RunFailureKind::Provision,
        mriya::RunError::Wait { .. } | mriya::RunError::BootstrapTimeout { .. } => {
            RunFailureKind::Wait
        }
        mriya::RunError::SshReadiness { .. } => RunFailureKind::SshReadiness,
        mriya::RunError::Provisioning { .. } => RunFailureKind::Provisioning,
        mriya::RunError::ProvisioningTimeout { .. } => RunFailureKind::ProvisioningTimeout,
        mriya::RunError::Sync { .. } => RunFailureKind::Sync,
        mriya::RunError::Mount { .. } => RunFailureKind::Mount,
        mriya::RunError::CacheMount { .. } => RunFailureKind::CacheMount,
        mriya::RunError::Remote { .. } => RunFailureKind::Remote,
        mriya::RunError::Teardown { .. } => RunFailureKind::Teardown,
        mriya::RunError::WrapperFailed { .. }
        | mriya::RunError::InvalidCompare { .. }
        | mriya::RunError::InvalidDestination { .. }
        | mriya::RunError::DeadlineUnresolved { .. }
        | mriya::RunError::Interrupted { .. }
        | mriya::RunError::Expired { .. } => RunFailureKind::Other,
        mriya::RunError::Cleanup { .. } | mriya::RunError::Cancelled(_) => RunFailureKind::Cleanup,
    }
}

#[then("the run result exit code is \"{code}\"")]
fn run_exit_code(run_context_result: &RunContextResult, code: i32) -> Result<(), StepError> {
    let run_context = context(run_context_result)?;
    let Some(result) = &run_context.outcome else {
        return Err(StepError::Assertion(String::from("missing outcome")));
    };

    match result {
        RunResult::Success(RemoteCommandOutput {
            exit_code: Some(actual),
            ..
        }) if *actual == code => Ok(()),
        RunResult::Success(other) => Err(StepError::Assertion(format!(
            "expected exit code {code}, got {:?}",
            other.exit_code
        ))),
        RunResult::Failure(err) => Err(StepError::Assertion(format!(
            "run failed unexpectedly: {}",
            err.message
        ))),
    }
}

/// Requires a destroy that actually succeeded, not merely an attempted one.
///
/// The scripted backend increments its attempt counter before returning a
/// scripted failure, so asserting `destroy_calls() > 0` would pass for a
/// teardown that failed. Scenarios that script a failing destroy assert that
/// failure separately instead of using this step.
#[then("the instance is cleaned up")]
fn instance_cleaned_up(run_context_result: &RunContextResult) -> Result<(), StepError> {
    let run_context = context(run_context_result)?;
    if run_context.backend.successful_destroy_calls() > 0 {
        Ok(())
    } else {
        Err(StepError::Assertion(format!(
            "backend.cleanup must destroy the instance successfully; attempts: {}, events: {:?}",
            run_context.backend.destroy_calls(),
            run_context.backend.events()
        )))
    }
}

pub(super) fn assert_failure_contains(
    run_context: &RunContext,
    expected_substring: &str,
) -> Result<(), StepError> {
    let Some(result) = &run_context.outcome else {
        return Err(StepError::Assertion(String::from("missing outcome")));
    };

    match result {
        RunResult::Failure(failure) if failure.message.contains(expected_substring) => Ok(()),
        other => Err(StepError::Assertion(format!(
            "unexpected outcome: {other:?}"
        ))),
    }
}

#[then("the run error is a provisioning timeout")]
fn provisioning_timeout(run_context_result: &RunContextResult) -> Result<(), StepError> {
    let run_context = context(run_context_result)?;
    let Some(result) = &run_context.outcome else {
        return Err(StepError::Assertion(String::from("missing outcome")));
    };

    match result {
        RunResult::Failure(failure) if failure.kind == RunFailureKind::ProvisioningTimeout => {
            Ok(())
        }
        RunResult::Failure(failure) => Err(StepError::Assertion(format!(
            "expected provisioning timeout, got {kind:?}: {message}",
            kind = failure.kind,
            message = failure.message
        ))),
        RunResult::Success(_) => Err(StepError::Assertion(String::from(
            "expected failure, got success",
        ))),
    }
}

#[then("the run error includes a cleanup failure note")]
fn cleanup_failure_note_present(run_context_result: &RunContextResult) -> Result<(), StepError> {
    cleanup_failure_reported(run_context_result)
}

#[then("the run error mentions sync failure")]
fn sync_failure_reported(run_context_result: &RunContextResult) -> Result<(), StepError> {
    let run_context = context(run_context_result)?;
    assert_failure_contains(run_context, "sync")
}

#[then("the run error mentions provisioning failure")]
fn provisioning_failure_reported(run_context_result: &RunContextResult) -> Result<(), StepError> {
    let run_context = context(run_context_result)?;
    assert_failure_contains(run_context, "provisioning")
}

#[then("teardown failure is reported")]
fn teardown_failure_reported(run_context_result: &RunContextResult) -> Result<(), StepError> {
    cleanup_failure_reported(run_context_result)
}

/// Requires the run failure to report that cleanup failed or could not verify.
///
/// Cleanup with residual resources renders `cleanup could not verify`, while a
/// failure with only causes renders `cleanup failed`; either satisfies the
/// scenarios that assert teardown was reported.
fn cleanup_failure_reported(run_context_result: &RunContextResult) -> Result<(), StepError> {
    let run_context = context(run_context_result)?;
    let Some(RunResult::Failure(failure)) = &run_context.outcome else {
        return Err(StepError::Assertion(String::from("expected a run failure")));
    };
    let reports_cleanup = failure.message.contains("cleanup failed")
        || failure.message.contains("cleanup could not verify");
    if reports_cleanup {
        Ok(())
    } else {
        Err(StepError::Assertion(format!(
            "the run failure must report cleanup: {}",
            failure.message
        )))
    }
}
