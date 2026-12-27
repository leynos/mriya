//! Step definitions for the recorded-run manifest.

use mriya::{
    AllocationScope,
    CancelHandle,
    Cancellation,
    ManifestMode,
    RequestRecord,
    ResourceLedger,
    RunManifest,
    RunOrchestrator,
    RunRecorder,
    RunStatus,
    sync::Syncer,
    test_support::ScriptedRunner,
};
use rstest_bdd_macros::{given, then, when};
use tokio::runtime::Runtime;

use super::{
    bdd_steps::{StepError, context},
    test_doubles::ScriptedBackend,
    test_helpers::{
        RunContext,
        RunContextResult,
        RunFailure,
        RunFailureKind,
        RunResult,
        RunTestError,
    },
};

/// Queues a successful host probe response.
#[given("the host probe reports a known CPU")]
fn host_probe_reports_a_cpu(
    run_context_result: RunContextResult,
) -> Result<RunContextResult, StepError> {
    let run_context = run_context_result?;
    run_context.runner.push_output(
        Some(0),
        concat!(
            "cpu_model=Test CPU\n",
            "cpu_count=4\n",
            "kernel=6.1.0-test\n",
            "architecture=x86_64\n",
            "memory_kb=1024\n",
            "utc_clock=2026-12-24T15:00:00Z\n"
        ),
        "",
    );
    Ok(Ok(run_context))
}

#[given("the run is cancelled during readiness")]
fn cancel_during_readiness(
    run_context_result: RunContextResult,
) -> Result<RunContextResult, StepError> {
    let mut run = run_context_result?;
    run.cancel_on_ready = true;
    Ok(Ok(run))
}

#[when("I orchestrate a recorded run for \"{command}\"")]
fn recorded_run(
    run_context_result: RunContextResult,
    command: String,
) -> Result<RunContextResult, StepError> {
    let runtime = Runtime::new().map_err(|err| StepError::Assertion(err.to_string()))?;
    let run_context = run_context_result?;
    let orchestrator = orchestrator_for(&run_context)?;
    let request = run_context.request.clone();
    let source = run_context.source.clone();
    let ledger = ResourceLedger::in_memory(AllocationScope::new(
        request.zone.clone(),
        request.project_id.clone(),
    ));
    let cancellation = Cancellation::never();
    let mut manifest = RunManifest::new_at(
        "run-1",
        ManifestMode::Run,
        RequestRecord::from_request(&request, |kind| kind.label().to_owned()),
        String::from("2026-01-01T00:00:00Z"),
    );
    let command_vector = command
        .split_whitespace()
        .map(str::to_owned)
        .collect::<Vec<_>>();
    let result = {
        let mut recorder = RunRecorder::new(&mut manifest, command_vector);
        runtime.block_on(orchestrator.execute_recorded(
            &mriya::RunInputs {
                request: &request,
                ledger: &ledger,
                source: (&source).into(),
                remote_command: &command,
                cancellation: &cancellation,
                staged: true,
            },
            &mut recorder,
        ))
    };

    let outcome = match result {
        Ok(output) => RunResult::Success(output),
        Err(err) => RunResult::Failure(RunFailure {
            kind: RunFailureKind::Other,
            message: err.to_string(),
            exit_code: err.exit_code(),
        }),
    };
    Ok(Ok(run_context.after_run(outcome, &command, Some(manifest))))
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
        orchestrator = orchestrator.with_gate(mriya::RunGate::new(None, Some(cancellation)));
    }
    if let Some(interval) = run_context.cloud_init_poll_interval_override {
        orchestrator = orchestrator.with_cloud_init_poll_interval(interval);
    }
    if let Some(timeout) = run_context.cloud_init_wait_timeout_override {
        orchestrator = orchestrator.with_cloud_init_wait_timeout(timeout);
    }
    Ok(orchestrator)
}

#[then("the recorded manifest contains the instance, host and invocation")]
fn manifest_contains_success_facts(run_context_result: &RunContextResult) -> Result<(), StepError> {
    let run_context = context(run_context_result)?;
    let manifest = run_context
        .manifest
        .as_ref()
        .ok_or_else(|| StepError::Assertion(String::from("no manifest was recorded")))?;

    check_instance_and_host(manifest)?;
    check_timestamps(manifest)?;
    check_invocation(manifest)?;
    check_exact_transfer(run_context)?;
    check_completed(manifest)
}

/// Checks the instance and host records the manifest carries.
fn check_instance_and_host(manifest: &RunManifest) -> Result<(), StepError> {
    let instance = manifest
        .instance
        .as_ref()
        .ok_or_else(|| StepError::Assertion(String::from("the instance was not recorded")))?;
    if instance.id != "scripted-id" {
        return Err(StepError::Assertion(format!(
            "unexpected instance id: {}",
            instance.id
        )));
    }
    let host = manifest
        .host
        .as_ref()
        .ok_or_else(|| StepError::Assertion(String::from("the host was not recorded")))?;
    if host.cpu_model.as_deref() != Some("Test CPU") {
        return Err(StepError::Assertion(format!(
            "unexpected host record: {host:?}"
        )));
    }
    if host.remote_utc_clock.as_deref() != Some("2026-12-24T15:00:00Z") {
        return Err(StepError::Assertion(format!(
            "the guest UTC clock must be recorded: {host:?}"
        )));
    }
    Ok(())
}

/// Checks the lifecycle timestamps a recorded run establishes.
fn check_timestamps(manifest: &RunManifest) -> Result<(), StepError> {
    if manifest.ready_at.is_none() || manifest.synced_at.is_none() {
        return Err(StepError::Assertion(format!(
            "the manifest must record ready and sync timestamps: ready={:?} synced={:?}",
            manifest.ready_at, manifest.synced_at
        )));
    }
    Ok(())
}

/// Checks the single successful invocation the recorded manifest carries.
fn check_invocation(manifest: &RunManifest) -> Result<(), StepError> {
    let invocation = manifest
        .invocations
        .first()
        .ok_or_else(|| StepError::Assertion(String::from("no invocation was recorded")))?;
    if manifest.invocations.len() != 1 {
        return Err(StepError::Assertion(format!(
            "expected one invocation, got {}",
            manifest.invocations.len()
        )));
    }
    if invocation.exit_code == Some(0) {
        Ok(())
    } else {
        Err(StepError::Assertion(format!(
            "unexpected invocation: {invocation:?}"
        )))
    }
}

/// Checks that the staged tree was transferred exactly, not filtered.
fn check_exact_transfer(run_context: &RunContext) -> Result<(), StepError> {
    let rsync = run_context
        .runner
        .invocations()
        .into_iter()
        .find(|rsync_invocation| rsync_invocation.program == run_context.sync_config.rsync_bin)
        .ok_or_else(|| {
            StepError::Assertion(String::from(
                "the recorded run did not transfer the staged tree",
            ))
        })?;
    let args = rsync
        .args
        .iter()
        .map(|arg| arg.to_string_lossy().into_owned())
        .collect::<Vec<_>>();
    if args.iter().any(|arg| arg.contains("--filter")) {
        return Err(StepError::Assertion(format!(
            "a recorded transfer must not reapply the .gitignore filter: {args:?}"
        )));
    }
    if !args.iter().any(|arg| arg == "--checksum") {
        return Err(StepError::Assertion(format!(
            "a recorded transfer must compare contents: {args:?}"
        )));
    }
    Ok(())
}

/// Checks the outcome and teardown of a successful recorded run.
fn check_completed(manifest: &RunManifest) -> Result<(), StepError> {
    if manifest.outcome.status != RunStatus::Completed {
        return Err(StepError::Assertion(format!(
            "unexpected outcome: {:?}",
            manifest.outcome.status
        )));
    }
    let teardown = manifest
        .teardown
        .as_ref()
        .ok_or_else(|| StepError::Assertion(String::from("teardown was not recorded")))?;
    if teardown.succeeded {
        Ok(())
    } else {
        Err(StepError::Assertion(String::from(
            "teardown was recorded as failed",
        )))
    }
}

#[then("the recorded manifest status is \"{status}\"")]
fn recorded_manifest_status(
    run_context_result: &RunContextResult,
    status: String,
) -> Result<(), StepError> {
    let expected = match status.as_str() {
        "interrupted" => RunStatus::Interrupted,
        "expired" => RunStatus::Expired,
        "completed" => RunStatus::Completed,
        "failed" => RunStatus::Failed,
        other => {
            return Err(StepError::Assertion(format!(
                "unknown manifest status `{other}`"
            )));
        }
    };
    let run_context = context(run_context_result)?;
    let manifest = run_context
        .manifest
        .as_ref()
        .ok_or_else(|| StepError::Assertion(String::from("no manifest was recorded")))?;
    if manifest.outcome.status == expected {
        Ok(())
    } else {
        Err(StepError::Assertion(format!(
            "expected manifest status {expected:?}, got {:?}",
            manifest.outcome.status
        )))
    }
}

#[then("the recorded manifest reports a failed run")]
fn manifest_reports_failure(run_context_result: &RunContextResult) -> Result<(), StepError> {
    let run_context = context(run_context_result)?;
    let manifest = run_context
        .manifest
        .as_ref()
        .ok_or_else(|| StepError::Assertion(String::from("no manifest was recorded")))?;

    if manifest.outcome.status != RunStatus::Failed {
        return Err(StepError::Assertion(format!(
            "expected a failed outcome, got {:?}",
            manifest.outcome.status
        )));
    }
    if manifest.instance.is_none() {
        return Err(StepError::Assertion(String::from(
            "the created instance was not recorded",
        )));
    }
    let teardown = manifest
        .teardown
        .as_ref()
        .ok_or_else(|| StepError::Assertion(String::from("teardown was not recorded")))?;
    if !teardown.succeeded {
        return Err(StepError::Assertion(String::from(
            "the failure cleanup teardown was not recorded",
        )));
    }
    Ok(())
}
