//! BDD steps for the `init` side of the SSH access gate and helper payload.
//!
//! The gate scenarios run the real `InitOrchestrator` against the scripted
//! volume backend, so the zero-volume-create assertions describe the production
//! order. The ephemeral scenarios drive the CLI preparation sequence and then
//! the orchestrator, proving that the helper receives only Mriya's own key
//! script while caller user-data stays off the formatter.

use mriya::{
    ProjectKeyStatus,
    ssh_access::SshAccessError,
    sync::{SshAccessMode, Syncer},
};
use rstest_bdd_macros::{given, when};

use super::{
    bdd_steps::{StepError, execute_init},
    test_helpers::{InitContext, InitContextResult, InitFailure, InitFailureKind, InitResult},
};
use crate::ssh_access_support::{FORBIDDEN_REASON, MISSING_IDENTITY_PATH, prepare_cli_access};

/// Applies `mode` to the scenario's sync configuration.
fn apply_mode(
    init_context_result: InitContextResult,
    mode: SshAccessMode,
) -> Result<InitContextResult, StepError> {
    let mut init_context = init_context_result?;
    init_context.sync_config.ssh_access = mode;
    if mode == SshAccessMode::Ephemeral {
        init_context.sync_config.ssh_identity_file = None;
    }
    Ok(Ok(init_context))
}

/// Records an access preparation failure on `init_context`.
fn record_access_failure(init_context: &mut InitContext, error: &SshAccessError) {
    init_context.outcome = Some(InitResult::Failure(InitFailure {
        kind: InitFailureKind::SshAccess,
        message: error.to_string(),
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
    let expected_message = expected.to_string();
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
            reason: String::from(FORBIDDEN_REASON),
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

/// Prepares the scenario's SSH access and attaches the helper payload.
///
/// Returns `None` after recording an access failure on `init_context`, so the
/// step can finish without touching the orchestrator.
fn prepare_helper_request(
    init_context: &mut InitContext,
) -> Option<mriya::ssh_access::PreparedAccess> {
    let prepared = match prepare_cli_access(
        &init_context.sync_config,
        &init_context.identity_home,
        &init_context.workspace,
        init_context.key_generation_fails,
    ) {
        Ok(prepared) => prepared,
        Err(error) => {
            record_access_failure(init_context, &error);
            return None;
        }
    };
    init_context.ephemeral_key_path = prepared.key().map(|key| key.private_key_path().to_string());
    match prepared.helper_user_data() {
        Ok(helper) => {
            init_context.request.helper_user_data = helper;
            Some(prepared)
        }
        Err(error) => {
            prepared
                .close()
                .expect("prepared access cleanup should succeed");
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
    let mut init_context = init_context_result?;
    if let Some(prepared) = prepare_helper_request(&mut init_context) {
        close_prepared(prepared)?;
    }
    Ok(Ok(init_context))
}

#[when("I prepare the cache volume with the prepared SSH access")]
fn prepare_with_access(
    init_context_result: InitContextResult,
) -> Result<InitContextResult, StepError> {
    let mut init_context = init_context_result?;
    let Some(prepared) = prepare_helper_request(&mut init_context) else {
        return Ok(Ok(init_context));
    };
    let syncer = Syncer::from_prepared(prepared.config().clone(), init_context.runner.clone())
        .map_err(super::test_helpers::InitTestError::from)
        .map_err(StepError::from)?;
    let result = execute_init(init_context, syncer)?;
    close_prepared(prepared)?;
    Ok(result)
}
