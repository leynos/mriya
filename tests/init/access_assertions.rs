//! Assertion steps for the `init` side of the SSH access gate.
//!
//! Kept apart from the arrangement and execution steps so both files stay
//! within the repository's module-size budget.

use mriya::ssh_access::{SshAccessError, SshAccessRefusal};
use rstest_bdd_macros::then;

use super::{
    access_steps::assert_exact_failure,
    bdd_steps::StepError,
    test_helpers::{InitContextResult, InitFailure, InitResult},
};
use crate::ssh_access_support::{FORBIDDEN_REASON, KEY_GENERATION_FAILURE, MISSING_IDENTITY_PATH};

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

#[then("the init project key status was queried for the requested project")]
fn status_queried_for_project(init_context_result: InitContextResult) -> Result<(), StepError> {
    let init_context = init_context_result
        .as_ref()
        .map_err(|err| StepError::Assertion(err.to_string()))?;
    let expected = init_context.request.instance_request.project_id.clone();
    match init_context.backend.status_project() {
        Some(project) if project == expected => Ok(()),
        other => Err(StepError::Assertion(format!(
            "expected the project key status query to use {expected:?}, got {other:?}"
        ))),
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
    let path = std::path::Path::new(key_path);
    let Some(directory) = path.parent() else {
        return Err(StepError::Assertion(format!(
            "the ephemeral key path {key_path} has no parent directory"
        )));
    };
    if path.exists() {
        Err(StepError::Assertion(format!(
            "the ephemeral key {key_path} must be removed after teardown"
        )))
    } else if directory.exists() {
        Err(StepError::Assertion(format!(
            "the ephemeral key directory {} must be removed after teardown",
            directory.display()
        )))
    } else {
        Ok(())
    }
}
