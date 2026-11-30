//! Step definitions for the recorded-run manifest.

use mriya::{
    ManifestMode,
    RequestRecord,
    RunManifest,
    RunOrchestrator,
    RunRecorder,
    RunStatus,
    sync::Syncer,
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
            "memory_kb=1024\n"
        ),
        "",
    );
    Ok(Ok(run_context))
}

#[when("I orchestrate a recorded run for \"{command}\"")]
fn recorded_run(
    run_context_result: RunContextResult,
    command: String,
) -> Result<RunContextResult, StepError> {
    let runtime = Runtime::new().map_err(|err| StepError::Assertion(err.to_string()))?;
    let run_context = run_context_result?;
    let RunContext {
        backend,
        runner,
        sync_config,
        request,
        source,
        cloud_init_poll_interval_override,
        cloud_init_wait_timeout_override,
        source_tmp,
        ..
    } = run_context;

    let syncer = Syncer::new(sync_config.clone(), runner.clone())
        .map_err(RunTestError::from)
        .map_err(StepError::from)?;
    let mut orchestrator: RunOrchestrator<ScriptedBackend, mriya::test_support::ScriptedRunner> =
        RunOrchestrator::new(backend.clone(), syncer);
    if let Some(interval) = cloud_init_poll_interval_override {
        orchestrator = orchestrator.with_cloud_init_poll_interval(interval);
    }
    if let Some(timeout) = cloud_init_wait_timeout_override {
        orchestrator = orchestrator.with_cloud_init_wait_timeout(timeout);
    }

    let mut manifest = RunManifest::new(
        "run-1",
        ManifestMode::Run,
        RequestRecord::from_request(&request),
    );
    let command_vector = command
        .split_whitespace()
        .map(str::to_owned)
        .collect::<Vec<_>>();
    let requested_command = command.clone();
    let result = {
        let mut recorder = RunRecorder::new(&mut manifest, command_vector);
        runtime.block_on(orchestrator.execute_recorded(
            &mriya::RunInputs {
                request: &request,
                source: &source,
                remote_command: &command,
            },
            &mut recorder,
        ))
    };

    let result_enum = match result {
        Ok(output) => RunResult::Success(output),
        Err(err) => RunResult::Failure(RunFailure {
            kind: RunFailureKind::Other,
            message: err.to_string(),
        }),
    };

    Ok(Ok(RunContext {
        backend,
        runner,
        sync_config,
        request,
        source,
        cloud_init_poll_interval_override,
        cloud_init_wait_timeout_override,
        outcome: Some(result_enum),
        requested_command: Some(requested_command),
        manifest: Some(manifest),
        source_tmp,
    }))
}

#[then("the recorded manifest contains the instance, host and invocation")]
fn manifest_contains_success_facts(run_context_result: &RunContextResult) -> Result<(), StepError> {
    let run_context = context(run_context_result)?;
    let manifest = run_context
        .manifest
        .as_ref()
        .ok_or_else(|| StepError::Assertion(String::from("no manifest was recorded")))?;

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
    if manifest.invocations.len() != 1 {
        return Err(StepError::Assertion(format!(
            "expected one invocation, got {}",
            manifest.invocations.len()
        )));
    }
    let invocation = manifest
        .invocations
        .first()
        .ok_or_else(|| StepError::Assertion(String::from("no invocation was recorded")))?;
    if invocation.exit_code != Some(0) {
        return Err(StepError::Assertion(format!(
            "unexpected invocation: {invocation:?}"
        )));
    }
    let rsync = run_context
        .runner
        .invocations()
        .into_iter()
        .find(|rsync_invocation| rsync_invocation.program == run_context.sync_config.rsync_bin);
    let transfer = rsync.ok_or_else(|| {
        StepError::Assertion(String::from(
            "the recorded run did not transfer the staged tree",
        ))
    })?;
    let args = transfer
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
    if !teardown.succeeded {
        return Err(StepError::Assertion(String::from(
            "teardown was recorded as failed",
        )));
    }
    Ok(())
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
