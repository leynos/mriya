//! BDD steps for the pre-allocation SSH access prerequisite and gate.
//!
//! Gate-refusal scenarios drive the real run orchestrator with a scripted
//! backend, so their zero-create and refusal-text assertions describe the path
//! a user reaches. Preparation failures reuse the CLI preparation sequence
//! before the orchestrator is invoked, which is where a key-generation or
//! user-data composition failure stops the run in production.

use std::fmt::Write as _;

use mriya::{
    ProjectKeyStatus,
    RunOrchestrator,
    ssh_access::{SshAccessError, SshAccessMode},
    sync::Syncer,
};
use rstest_bdd_macros::{given, when};
use tokio::runtime::Runtime;

use super::{
    bdd_steps::{StepError, context, run_failure_kind},
    test_doubles::ScriptedBackend,
    test_helpers::{RunContext, RunContextResult, RunFailure, RunFailureKind, RunResult},
};
use crate::{
    run_access_support::prepare_gated_scenario_run,
    ssh_access_support::{FORBIDDEN_DETAIL, MISSING_IDENTITY_PATH, ScenarioAccess, access_env},
    sync_config::sync_config,
};

/// Applies `mode` to the scenario's sync configuration.
///
/// Ephemeral mode rejects a user-configured identity file, so the fixture
/// identity is cleared while the orchestrator owns the generated key path.
fn apply_mode(
    run_context_result: RunContextResult,
    mode: SshAccessMode,
) -> Result<RunContextResult, StepError> {
    let mut run_context = run_context_result?;
    run_context.sync_config.ssh_access = mode.into();
    if mode == SshAccessMode::Ephemeral {
        run_context.sync_config.ssh_identity_file = None;
    }
    Ok(Ok(run_context))
}

/// Records `error` as an SSH access failure on `run_context`.
fn record_access_failure(run_context: &mut RunContext, error: &SshAccessError) {
    run_context.outcome = Some(RunResult::Failure(RunFailure {
        kind: RunFailureKind::SshAccess,
        message: mriya::presentation::ssh_access::render_ssh_access_error(error),
        exit_code: None,
    }));
}

/// Asserts that the recorded run failed with `expected` exactly.
pub(super) fn assert_exact_failure(
    run_context_result: &RunContextResult,
    expected: &SshAccessError,
) -> Result<(), StepError> {
    let run_context = context(run_context_result)?;
    let Some(RunResult::Failure(failure)) = &run_context.outcome else {
        return Err(StepError::Assertion(String::from("missing failure")));
    };
    let expected_message = mriya::presentation::ssh_access::render_ssh_access_error(expected);
    if failure.kind == RunFailureKind::SshAccess && failure.message == expected_message {
        Ok(())
    } else {
        Err(StepError::Assertion(format!(
            "expected `{expected_message}`, got {:?}: {}",
            failure.kind, failure.message
        )))
    }
}

#[given("the run request targets project \"{project}\"")]
fn request_project(
    run_context_result: RunContextResult,
    project: String,
) -> Result<RunContextResult, StepError> {
    let mut run_context = run_context_result?;
    run_context.request.project_id = project;
    Ok(Ok(run_context))
}

#[given("the project key listing is empty")]
fn project_keys_empty(run_context_result: RunContextResult) -> Result<RunContextResult, StepError> {
    let run_context = run_context_result?;
    run_context
        .backend
        .with_project_key_status(ProjectKeyStatus::Empty);
    Ok(Ok(run_context))
}

#[given("the project key listing is forbidden")]
fn project_keys_forbidden(
    run_context_result: RunContextResult,
) -> Result<RunContextResult, StepError> {
    let run_context = run_context_result?;
    run_context
        .backend
        .with_project_key_status(ProjectKeyStatus::Unknown {
            cause: mriya::backend::ProjectKeyUnknownCause::Forbidden,
            detail: String::from(FORBIDDEN_DETAIL),
        });
    Ok(Ok(run_context))
}

#[given("the configured SSH identity file is missing")]
fn identity_file_missing(
    run_context_result: RunContextResult,
) -> Result<RunContextResult, StepError> {
    let mut run_context = run_context_result?;
    run_context.sync_config.ssh_identity_file = Some(String::from(MISSING_IDENTITY_PATH));
    Ok(Ok(run_context))
}

#[given("the SSH access mode is \"{mode}\"")]
fn access_mode(
    run_context_result: RunContextResult,
    mode: String,
) -> Result<RunContextResult, StepError> {
    let parsed = match mode.as_str() {
        "project-key" => SshAccessMode::ProjectKey,
        "ephemeral" => SshAccessMode::Ephemeral,
        "external" => SshAccessMode::External,
        other => {
            return Err(StepError::Assertion(format!(
                "unknown SSH access mode: {other}"
            )));
        }
    };
    apply_mode(run_context_result, parsed)
}

#[given("ephemeral key generation fails")]
fn ephemeral_generation_fails(
    run_context_result: RunContextResult,
) -> Result<RunContextResult, StepError> {
    let mut run_context = run_context_result?;
    run_context.key_generation_fails = true;
    Ok(Ok(run_context))
}

#[given("cloud-init user data is unsupported plain text")]
fn cloud_init_unsupported(
    run_context_result: RunContextResult,
) -> Result<RunContextResult, StepError> {
    let mut run_context = run_context_result?;
    run_context.request.cloud_init_user_data = Some(String::from("just some text\n"));
    Ok(Ok(run_context))
}

#[given("cloud-init user data is a cloud-config document")]
fn cloud_init_cloud_config(
    run_context_result: RunContextResult,
) -> Result<RunContextResult, StepError> {
    let mut run_context = run_context_result?;
    run_context.request.cloud_init_user_data =
        Some(String::from("#cloud-config\npackages:\n  - jq\n"));
    Ok(Ok(run_context))
}

#[given("the run fixture is reset")]
fn reset_sync_config(run_context_result: RunContextResult) -> Result<RunContextResult, StepError> {
    let mut run_context = run_context_result?;
    run_context.sync_config = sync_config();
    Ok(Ok(run_context))
}

/// Prepares the scenario's SSH access through the production gated path and
/// applies it to the run request.
///
/// Returns `None` after recording an access failure, so the step can finish
/// without building an orchestrator.
fn prepare_run_access(
    runtime: &Runtime,
    run_context: &mut RunContext,
) -> Option<mriya::ssh_access::PreparedAccess> {
    let backend = run_context.backend.clone();
    let scenario = ScenarioAccess {
        config: &run_context.sync_config,
        home: run_context.identity_home.as_str(),
        workspace: &run_context.source,
        key_generation_fails: run_context.key_generation_fails,
    };
    let result = runtime.block_on(prepare_gated_scenario_run(
        scenario,
        &mut run_context.request,
        &backend,
    ));
    match result {
        Ok(prepared) => {
            run_context.ephemeral_key_path = prepared
                .key()
                .map(|key| key.private_key_path().to_path_buf());
            Some(prepared)
        }
        Err(error) => {
            record_access_failure(run_context, &error);
            None
        }
    }
}

/// Closes `prepared`, surfacing a cleanup failure as a step error.
fn close_prepared(prepared: mriya::ssh_access::PreparedAccess) -> Result<(), StepError> {
    prepared
        .close()
        .map_err(|error| StepError::Assertion(format!("cleanup failed: {error}")))
}

#[when("I prepare the SSH access with the CLI sequence")]
fn prepare_cli_sequence(
    run_context_result: RunContextResult,
) -> Result<RunContextResult, StepError> {
    let runtime = Runtime::new().map_err(|err| StepError::Assertion(err.to_string()))?;
    let mut run_context = run_context_result?;
    if let Some(prepared) = prepare_run_access(&runtime, &mut run_context) {
        close_prepared(prepared)?;
    }
    Ok(Ok(run_context))
}

#[when("I orchestrate a remote run with the prepared SSH access")]
fn orchestrate_prepared(
    run_context_result: RunContextResult,
) -> Result<RunContextResult, StepError> {
    let runtime = Runtime::new().map_err(|err| StepError::Assertion(err.to_string()))?;
    let mut run_context = run_context_result?;
    let Some(prepared) = prepare_run_access(&runtime, &mut run_context) else {
        return Ok(Ok(run_context));
    };

    let syncer = Syncer::from_prepared(prepared.config().clone(), run_context.runner.clone())
        .map_err(super::test_helpers::RunTestError::from)
        .map_err(StepError::from)?;
    let mut orchestrator: RunOrchestrator<ScriptedBackend, _> =
        RunOrchestrator::new(run_context.backend.clone(), syncer)
            .with_env(access_env(&run_context.identity_home))
            .with_ssh_access_checked();
    if let Some(interval) = run_context.cloud_init_poll_interval_override {
        orchestrator = orchestrator.with_cloud_init_poll_interval(interval);
    }
    if let Some(timeout) = run_context.cloud_init_wait_timeout_override {
        orchestrator = orchestrator.with_cloud_init_wait_timeout(timeout);
    }
    if let Some(readiness) = run_context.access_readiness {
        orchestrator = orchestrator.with_ssh_readiness_policy(readiness);
    }

    let command = run_context
        .requested_command
        .clone()
        .unwrap_or_else(|| String::from("echo ok"));
    let request = run_context.request.clone();
    let source = run_context.source.clone();
    let command_for_run = command.clone();
    let result = runtime.block_on(async move {
        orchestrator
            .execute(&request, &source, command_for_run.as_str())
            .await
    });
    let close_result = prepared.close();
    run_context.requested_command = Some(command);
    run_context.outcome = Some(match result {
        Ok(output) => RunResult::Success(output),
        Err(err) => {
            let mut message = err.to_string();
            if let Err(error) = close_result {
                write!(message, "; cleanup warning: {error}")
                    .map_err(|write_err| StepError::Assertion(write_err.to_string()))?;
            }
            RunResult::Failure(RunFailure {
                kind: run_failure_kind(&err),
                message,
                exit_code: err.exit_code(),
            })
        }
    });
    Ok(Ok(run_context))
}
