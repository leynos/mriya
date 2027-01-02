//! BDD steps for the `init` side of the SSH access gate and helper payload.
//!
//! The gate scenarios run the real `InitOrchestrator` against the scripted
//! volume backend, so the zero-volume-create assertions describe the production
//! order. The ephemeral scenarios drive the CLI preparation sequence and then
//! the orchestrator, proving that the helper receives only Mriya's own key
//! script while caller user-data stays off the formatter.

use mriya::{
    ProjectKeyStatus,
    ssh_access::{SshAccessError, SshAccessMode},
    sync::Syncer,
};
use rstest_bdd_macros::{given, when};
use tokio::runtime::Runtime;

use super::{
    bdd_steps::{StepError, execute_init},
    test_helpers::{InitContext, InitContextResult, InitFailure, InitFailureKind, InitResult},
};
use crate::{
    init_access_support::prepare_gated_scenario_init,
    ssh_access_support::{FORBIDDEN_DETAIL, MISSING_IDENTITY_PATH, ScenarioAccess},
};

/// Applies `mode` to the scenario's sync configuration.
fn apply_mode(
    init_context_result: InitContextResult,
    mode: SshAccessMode,
) -> Result<InitContextResult, StepError> {
    let mut init_context = init_context_result?;
    init_context.sync_config.ssh_access = mode.into();
    if mode == SshAccessMode::Ephemeral {
        init_context.sync_config.ssh_identity_file = None;
    }
    Ok(Ok(init_context))
}

/// Records an access preparation failure on `init_context`.
fn record_access_failure(init_context: &mut InitContext, error: &SshAccessError) {
    init_context.outcome = Some(InitResult::Failure(InitFailure {
        kind: InitFailureKind::SshAccess,
        message: mriya::presentation::ssh_access::render_ssh_access_error(error),
    }));
}

/// Asserts the recorded outcome is exactly `expected`.
pub(super) fn assert_exact_failure(
    init_context_result: &InitContextResult,
    expected: &SshAccessError,
) -> Result<(), StepError> {
    let init_context = init_context_result
        .as_ref()
        .map_err(|err| StepError::Assertion(err.to_string()))?;
    let expected_message = mriya::presentation::ssh_access::render_ssh_access_error(expected);
    match &init_context.outcome {
        Some(InitResult::Failure(InitFailure { kind, message }))
            if *kind == InitFailureKind::SshAccess && *message == expected_message =>
        {
            Ok(())
        }
        other => Err(StepError::Assertion(format!(
            "expected `{expected_message}`, got {other:?}"
        ))),
    }
}

/// Records `status` as the backend's project SSH key answer.
fn set_project_key_status(
    init_context_result: InitContextResult,
    status: ProjectKeyStatus,
) -> Result<InitContextResult, StepError> {
    let init_context = init_context_result?;
    init_context.backend.with_project_key_status(status);
    Ok(Ok(init_context))
}

#[given("the init project key listing is empty")]
fn project_keys_empty(
    init_context_result: InitContextResult,
) -> Result<InitContextResult, StepError> {
    set_project_key_status(init_context_result, ProjectKeyStatus::Empty)
}

#[given("the init project key listing is forbidden")]
fn project_keys_forbidden(
    init_context_result: InitContextResult,
) -> Result<InitContextResult, StepError> {
    set_project_key_status(
        init_context_result,
        ProjectKeyStatus::Unknown {
            cause: mriya::backend::ProjectKeyUnknownCause::Forbidden,
            detail: String::from(FORBIDDEN_DETAIL),
        },
    )
}

#[given("the init SSH access mode is \"{mode}\"")]
fn access_mode(
    init_context_result: InitContextResult,
    mode: String,
) -> Result<InitContextResult, StepError> {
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
    apply_mode(init_context_result, parsed)
}

#[given("the init configured SSH identity file is missing")]
fn identity_file_missing(
    init_context_result: InitContextResult,
) -> Result<InitContextResult, StepError> {
    let mut init_context = init_context_result?;
    init_context.sync_config.ssh_identity_file = Some(String::from(MISSING_IDENTITY_PATH));
    Ok(Ok(init_context))
}

#[given("ephemeral init key generation fails")]
fn key_generation_fails(
    init_context_result: InitContextResult,
) -> Result<InitContextResult, StepError> {
    let mut init_context = init_context_result?;
    init_context.key_generation_fails = true;
    Ok(Ok(init_context))
}

#[given("the caller supplied cloud-init user data")]
fn caller_user_data(
    init_context_result: InitContextResult,
) -> Result<InitContextResult, StepError> {
    let mut init_context = init_context_result?;
    init_context.request.instance_request.cloud_init_user_data =
        Some(String::from("#cloud-config\npackages: [jq]\n"));
    Ok(Ok(init_context))
}

/// Prepares the scenario's SSH access through the production gated path and
/// attaches the helper payload.
///
/// Returns `None` after recording an access failure on `init_context`, so the
/// step can finish without touching the orchestrator.
fn prepare_helper_request(
    runtime: &Runtime,
    init_context: &mut InitContext,
) -> Option<mriya::ssh_access::PreparedAccess> {
    let backend = init_context.backend.clone();
    let scenario = ScenarioAccess {
        config: &init_context.sync_config,
        home: init_context.identity_home.as_str(),
        workspace: &init_context.workspace,
        key_generation_fails: init_context.key_generation_fails,
    };
    let result = runtime.block_on(prepare_gated_scenario_init(
        scenario,
        &mut init_context.request,
        &backend,
    ));
    match result {
        Ok(prepared) => {
            init_context.ephemeral_key_path =
                prepared.key().map(|key| key.private_key_path().to_string());
            Some(prepared)
        }
        Err(error) => {
            record_access_failure(init_context, &error);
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

#[when("I prepare the init SSH access with the CLI sequence")]
fn prepare_cli_sequence(
    init_context_result: InitContextResult,
) -> Result<InitContextResult, StepError> {
    let runtime = Runtime::new().map_err(|err| StepError::Assertion(err.to_string()))?;
    let mut init_context = init_context_result?;
    if let Some(prepared) = prepare_helper_request(&runtime, &mut init_context) {
        close_prepared(prepared)?;
    }
    Ok(Ok(init_context))
}

#[when("I prepare the cache volume with the prepared SSH access")]
fn prepare_with_access(
    init_context_result: InitContextResult,
) -> Result<InitContextResult, StepError> {
    let runtime = Runtime::new().map_err(|err| StepError::Assertion(err.to_string()))?;
    let mut init_context = init_context_result?;
    let Some(prepared) = prepare_helper_request(&runtime, &mut init_context) else {
        return Ok(Ok(init_context));
    };
    let syncer = Syncer::from_prepared(prepared.config().clone(), init_context.runner.clone())
        .map_err(super::test_helpers::InitTestError::from)
        .map_err(StepError::from)?;
    let result = execute_init(init_context, syncer, true)?;
    close_prepared(prepared)?;
    Ok(result)
}
