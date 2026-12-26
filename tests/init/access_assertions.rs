//! Assertion steps for the `init` side of the SSH access gate.
//!
//! Kept apart from the arrangement and execution steps so both files stay
//! within the repository's module-size budget.

use mriya::{
    InstanceRequest,
    ssh_access::{SshAccessError, SshAccessRefusal},
};
use rstest_bdd_macros::then;

use super::{
    access_steps::assert_exact_failure,
    bdd_steps::StepError,
    test_helpers::{InitContext, InitContextResult, InitFailure, InitResult},
};
use crate::ssh_access_support::{FORBIDDEN_DETAIL, KEY_GENERATION_FAILURE, MISSING_IDENTITY_PATH};

/// Borrows the init context from a fixture result.
fn init_context(init_context_result: &InitContextResult) -> Result<&InitContext, StepError> {
    init_context_result
        .as_ref()
        .map_err(|err| StepError::Assertion(err.to_string()))
}

/// Asserts a counter equals `expected`, reporting `label` on mismatch.
fn assert_count(actual: u32, expected: u32, label: &str) -> Result<(), StepError> {
    if actual == expected {
        Ok(())
    } else {
        Err(StepError::Assertion(format!(
            "expected {expected} {label}, got {actual}"
        )))
    }
}

/// Returns the created helper request, failing when none was recorded.
fn created_request(init_context_result: &InitContextResult) -> Result<InstanceRequest, StepError> {
    init_context(init_context_result)?
        .backend
        .created_request()
        .ok_or_else(|| StepError::Assertion(String::from("expected a created request")))
}

/// Asserts the created helper request's cloud-init user-data satisfies `check`.
fn assert_helper_user_data(
    init_context_result: &InitContextResult,
    check: impl FnOnce(&str) -> bool,
    message: &str,
) -> Result<(), StepError> {
    let request = created_request(init_context_result)?;
    let user_data = request
        .cloud_init_user_data
        .as_deref()
        .ok_or_else(|| StepError::Assertion(format!("expected {message}")))?;
    if check(user_data) {
        Ok(())
    } else {
        Err(StepError::Assertion(format!(
            "expected {message}, got: {user_data}"
        )))
    }
}

/// Asserts the project key status query used `expected`.
fn assert_status_project(
    init_context_result: &InitContextResult,
    expected: &str,
) -> Result<(), StepError> {
    match init_context(init_context_result)?.backend.status_project() {
        Some(project) if project == expected => Ok(()),
        other => Err(StepError::Assertion(format!(
            "expected the project key status query to use {expected:?}, got {other:?}"
        ))),
    }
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
            cause: mriya::backend::ProjectKeyUnknownCause::Forbidden,
            detail: String::from(FORBIDDEN_DETAIL),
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
    match &init_context(init_context_result)?.outcome {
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
    assert_count(
        init_context(init_context_result)?
            .backend
            .instance_creates(),
        0,
        "helper creates",
    )
}

#[then("the init project key status was queried for the requested project")]
fn status_queried_for_project(init_context_result: &InitContextResult) -> Result<(), StepError> {
    let expected = init_context(init_context_result)?
        .request
        .instance_request
        .project_id
        .clone();
    assert_status_project(init_context_result, &expected)
}

#[then("the init project key status was not queried")]
fn status_not_queried(init_context_result: &InitContextResult) -> Result<(), StepError> {
    assert_count(
        init_context(init_context_result)?.backend.status_calls(),
        0,
        "status calls",
    )
}

#[then("the helper instance is created exactly once")]
fn helper_created_once(init_context_result: &InitContextResult) -> Result<(), StepError> {
    assert_count(
        init_context(init_context_result)?
            .backend
            .instance_creates(),
        1,
        "helper create",
    )
}

#[then("the created helper request carries only the key-installation script")]
fn helper_carries_script(init_context_result: &InitContextResult) -> Result<(), StepError> {
    assert_helper_user_data(
        init_context_result,
        |user_data| {
            user_data.starts_with("#!/bin/sh\nset -eu\n") && !user_data.contains("packages: [jq]")
        },
        "only the key script",
    )
}

#[then("the preflight request keeps the caller cloud-init user data")]
fn preflight_keeps_caller_user_data(
    init_context_result: &InitContextResult,
) -> Result<(), StepError> {
    let request = init_context(init_context_result)?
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
    let request = created_request(init_context_result)?;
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
    let Some(key_path) = init_context(init_context_result)?
        .ephemeral_key_path
        .as_deref()
    else {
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
