//! BDD steps for the `init` side of the SSH access gate and helper payload.
//!
//! The gate scenarios run the real `InitOrchestrator` against the scripted
//! volume backend, so the zero-volume-create assertions describe the production
//! order. The ephemeral scenarios drive the CLI preparation sequence and then
//! the orchestrator, proving that the helper receives only Mriya's own key
//! script while caller user-data stays off the formatter.

use mriya::{
    ProjectKeyStatus,
    ssh_access::{SshAccessError, SshAccessRefusal},
    sync::{SshAccessMode, Syncer},
};
use rstest_bdd_macros::{given, then, when};

use super::{
    bdd_steps::{StepError, execute_init},
    test_helpers::{InitContext, InitContextResult, InitFailure, InitFailureKind, InitResult},
};
use crate::ssh_access_support::{
    FORBIDDEN_REASON,
    KEY_GENERATION_FAILURE,
    MISSING_IDENTITY_PATH,
    prepare_cli_access,
};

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
fn assert_exact_failure(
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

#[given("the init project key listing is empty")]
fn project_keys_empty(
    init_context_result: InitContextResult,
) -> Result<InitContextResult, StepError> {
    let init_context = init_context_result?;
    init_context
        .backend
        .with_project_key_status(ProjectKeyStatus::Empty);
    Ok(Ok(init_context))
}

#[given("the init project key listing is forbidden")]
fn project_keys_forbidden(
    init_context_result: InitContextResult,
) -> Result<InitContextResult, StepError> {
    let init_context = init_context_result?;
    init_context
        .backend
        .with_project_key_status(ProjectKeyStatus::Unknown {
            reason: String::from(FORBIDDEN_REASON),
        });
    Ok(Ok(init_context))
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

#[when("I prepare the init SSH access with the CLI sequence")]
fn prepare_cli_sequence(
    init_context_result: InitContextResult,
) -> Result<InitContextResult, StepError> {
    let mut init_context = init_context_result?;
    let prepared = match prepare_cli_access(
        &init_context.sync_config,
        &init_context.identity_home,
        init_context.key_generation_fails,
    ) {
        Ok(prepared) => prepared,
        Err(error) => {
            record_access_failure(&mut init_context, &error);
            return Ok(Ok(init_context));
        }
    };
    init_context.ephemeral_key_path = prepared.key().map(|key| key.private_key_path().to_string());
    match prepared.helper_user_data() {
        Ok(helper) => init_context.request.helper_user_data = helper,
        Err(error) => {
            prepared
                .close()
                .expect("prepared access cleanup should succeed");
            record_access_failure(&mut init_context, &error);
            return Ok(Ok(init_context));
        }
    }
    prepared
        .close()
        .expect("prepared access cleanup should succeed");
    Ok(Ok(init_context))
}

#[when("I prepare the cache volume with the prepared SSH access")]
fn prepare_with_access(
    init_context_result: InitContextResult,
) -> Result<InitContextResult, StepError> {
    let mut init_context = init_context_result?;
    let prepared = match prepare_cli_access(
        &init_context.sync_config,
        &init_context.identity_home,
        init_context.key_generation_fails,
    ) {
        Ok(prepared) => prepared,
        Err(error) => {
            record_access_failure(&mut init_context, &error);
            return Ok(Ok(init_context));
        }
    };
    init_context.ephemeral_key_path = prepared.key().map(|key| key.private_key_path().to_string());
    match prepared.helper_user_data() {
        Ok(helper) => init_context.request.helper_user_data = helper,
        Err(error) => {
            prepared
                .close()
                .expect("prepared access cleanup should succeed");
            record_access_failure(&mut init_context, &error);
            return Ok(Ok(init_context));
        }
    }
    let syncer = Syncer::from_prepared(prepared.config().clone(), init_context.runner.clone())
        .map_err(super::test_helpers::InitTestError::from)
        .map_err(StepError::from)?;
    let result = execute_init(init_context, syncer)?;
    prepared
        .close()
        .expect("prepared access cleanup should succeed");
    Ok(result)
}

#[then("the init error is exactly the no-project-keys refusal")]
fn no_project_keys_refusal(init_context_result: &InitContextResult) -> Result<(), StepError> {
    assert_exact_failure(
        init_context_result,
        &SshAccessError::Refused(SshAccessRefusal::NoProjectKeys),
    )
}

#[then("the init error is exactly the unconfirmed-listing refusal")]
fn unconfirmed_listing_refusal(init_context_result: &InitContextResult) -> Result<(), StepError> {
    assert_exact_failure(
        init_context_result,
        &SshAccessError::Refused(SshAccessRefusal::AccessUnconfirmed {
            reason: String::from(FORBIDDEN_REASON),
        }),
    )
}

#[then("the init error is exactly the missing-identity refusal")]
fn missing_identity_refusal(init_context_result: &InitContextResult) -> Result<(), StepError> {
    let message =
        cap_std::fs::File::open_ambient(MISSING_IDENTITY_PATH, cap_std::ambient_authority())
            .expect_err("the fixture path must not exist")
            .to_string();
    assert_exact_failure(
        init_context_result,
        &SshAccessError::IdentityFile {
            path: String::from(MISSING_IDENTITY_PATH),
            message,
        },
    )
}

#[then("the init error is exactly the key-generation failure")]
fn key_generation_refusal(init_context_result: &InitContextResult) -> Result<(), StepError> {
    assert_exact_failure(
        init_context_result,
        &SshAccessError::KeyGeneration {
            message: String::from(KEY_GENERATION_FAILURE),
        },
    )
}

#[then("the init error does not claim the project has no keys")]
fn error_does_not_claim_no_keys(init_context_result: &InitContextResult) -> Result<(), StepError> {
    let init_context = init_context_result
        .as_ref()
        .map_err(|err| StepError::Assertion(err.to_string()))?;
    match &init_context.outcome {
        Some(InitResult::Failure(InitFailure { message, .. }))
            if !message.contains("no project SSH key") =>
        {
            Ok(())
        }
        other => Err(StepError::Assertion(format!(
            "an unconfirmed listing must not claim no keys: {other:?}"
        ))),
    }
}

#[then("no helper instance is created")]
fn no_helper_created(init_context_result: &InitContextResult) -> Result<(), StepError> {
    let init_context = init_context_result
        .as_ref()
        .map_err(|err| StepError::Assertion(err.to_string()))?;
    let creates = init_context.backend.instance_creates();
    if creates == 0 {
        Ok(())
    } else {
        Err(StepError::Assertion(format!(
            "expected zero helper creates, got {creates}"
        )))
    }
}

#[then("the init project key status was not queried")]
fn status_not_queried(init_context_result: &InitContextResult) -> Result<(), StepError> {
    let init_context = init_context_result
        .as_ref()
        .map_err(|err| StepError::Assertion(err.to_string()))?;
    let calls = init_context.backend.status_calls();
    if calls == 0 {
        Ok(())
    } else {
        Err(StepError::Assertion(format!(
            "expected zero status calls, got {calls}"
        )))
    }
}

#[then("the helper instance is created exactly once")]
fn helper_created_once(init_context_result: &InitContextResult) -> Result<(), StepError> {
    let init_context = init_context_result
        .as_ref()
        .map_err(|err| StepError::Assertion(err.to_string()))?;
    let creates = init_context.backend.instance_creates();
    if creates == 1 {
        Ok(())
    } else {
        Err(StepError::Assertion(format!(
            "expected one helper create, got {creates}"
        )))
    }
}

#[then("the created helper request carries only the key-installation script")]
fn helper_carries_script(init_context_result: &InitContextResult) -> Result<(), StepError> {
    let init_context = init_context_result
        .as_ref()
        .map_err(|err| StepError::Assertion(err.to_string()))?;
    let request = init_context
        .backend
        .created_request()
        .ok_or_else(|| StepError::Assertion(String::from("expected a created request")))?;
    let user_data = request
        .cloud_init_user_data
        .as_deref()
        .ok_or_else(|| StepError::Assertion(String::from("expected helper user-data")))?;
    if user_data.starts_with("#!/bin/sh\nset -eu\n") && !user_data.contains("packages: [jq]") {
        Ok(())
    } else {
        Err(StepError::Assertion(format!(
            "expected only the key script, got: {user_data}"
        )))
    }
}

#[then("the preflight request keeps the caller cloud-init user data")]
fn preflight_keeps_caller_user_data(
    init_context_result: &InitContextResult,
) -> Result<(), StepError> {
    let init_context = init_context_result
        .as_ref()
        .map_err(|err| StepError::Assertion(err.to_string()))?;
    let request = init_context
        .backend
        .preflight_request()
        .ok_or_else(|| StepError::Assertion(String::from("expected a preflight request")))?;
    if request.cloud_init_user_data.as_deref() == Some("#cloud-config\npackages: [jq]\n") {
        Ok(())
    } else {
        Err(StepError::Assertion(format!(
            "preflight must see the original request unchanged: {:?}",
            request.cloud_init_user_data
        )))
    }
}

#[then("the created helper request attaches the created cache volume")]
fn helper_attaches_volume(init_context_result: &InitContextResult) -> Result<(), StepError> {
    let init_context = init_context_result
        .as_ref()
        .map_err(|err| StepError::Assertion(err.to_string()))?;
    let request = init_context
        .backend
        .created_request()
        .ok_or_else(|| StepError::Assertion(String::from("expected a created request")))?;
    if request.volume_id.as_deref() == Some("vol-123") {
        Ok(())
    } else {
        Err(StepError::Assertion(format!(
            "expected the created volume attached, got {:?}",
            request.volume_id
        )))
    }
}

#[then("the ephemeral init key directory is removed after teardown")]
fn key_directory_removed(init_context_result: &InitContextResult) -> Result<(), StepError> {
    let init_context = init_context_result
        .as_ref()
        .map_err(|err| StepError::Assertion(err.to_string()))?;
    let Some(key_path) = init_context.ephemeral_key_path.as_deref() else {
        return Err(StepError::Assertion(String::from(
            "expected an ephemeral key path",
        )));
    };
    if std::path::Path::new(key_path).exists() {
        Err(StepError::Assertion(format!(
            "the ephemeral key {key_path} must be removed after teardown"
        )))
    } else {
        Ok(())
    }
}
