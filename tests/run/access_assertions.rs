//! Assertion steps for the pre-allocation SSH access gate.
//!
//! Kept apart from the arrangement and execution steps so both files stay
//! within the repository's module-size budget.

use mriya::ssh_access::{SshAccessError, SshAccessRefusal};
use rstest_bdd_macros::then;

use super::{
    access_steps::assert_exact_failure,
    bdd_steps::{StepError, assert_failure_contains, context},
    test_helpers::{RunContextResult, RunFailureKind, RunResult},
};
use crate::ssh_access_support::{FORBIDDEN_REASON, KEY_GENERATION_FAILURE, MISSING_IDENTITY_PATH};

#[then("the run error is an SSH access failure")]
fn ssh_access_failure(run_context_result: &RunContextResult) -> Result<(), StepError> {
    let run_context = context(run_context_result)?;
    let Some(RunResult::Failure(failure)) = &run_context.outcome else {
        return Err(StepError::Assertion(String::from(
            "expected an SSH access failure",
        )));
    };
    if failure.kind == RunFailureKind::SshAccess {
        Ok(())
    } else {
        Err(StepError::Assertion(format!(
            "expected SshAccess failure, got {:?}: {}",
            failure.kind, failure.message
        )))
    }
}

#[then("the run error is exactly the no-project-keys refusal")]
fn no_project_keys_refusal(run_context_result: &RunContextResult) -> Result<(), StepError> {
    assert_exact_failure(
        run_context_result,
        &SshAccessError::Refused(SshAccessRefusal::NoProjectKeys),
    )
}

#[then("the run error is exactly the unconfirmed-listing refusal")]
fn unconfirmed_listing_refusal(run_context_result: &RunContextResult) -> Result<(), StepError> {
    assert_exact_failure(
        run_context_result,
        &SshAccessError::Refused(SshAccessRefusal::AccessUnconfirmed {
            reason: String::from(FORBIDDEN_REASON),
        }),
    )
}

#[then("the run error is exactly the missing-identity refusal")]
fn missing_identity_refusal(run_context_result: &RunContextResult) -> Result<(), StepError> {
    let message =
        cap_std::fs::File::open_ambient(MISSING_IDENTITY_PATH, cap_std::ambient_authority())
            .expect_err("the fixture path must not exist")
            .to_string();
    assert_exact_failure(
        run_context_result,
        &SshAccessError::IdentityFile {
            path: String::from(MISSING_IDENTITY_PATH),
            message,
        },
    )
}

#[then("the run error is exactly the key-generation failure")]
fn key_generation_refusal(run_context_result: &RunContextResult) -> Result<(), StepError> {
    assert_exact_failure(
        run_context_result,
        &SshAccessError::KeyGeneration {
            message: String::from(KEY_GENERATION_FAILURE),
        },
    )
}

#[then("the run error is exactly the user-data composition refusal")]
fn composition_refusal(run_context_result: &RunContextResult) -> Result<(), StepError> {
    assert_exact_failure(
        run_context_result,
        &SshAccessError::UserDataComposition {
            reason: String::from(
                "the configured user-data does not start with `#!`, `#cloud-config`, \
                 `#cloud-boothook` or `#include`; set MRIYA_SYNC_SSH_ACCESS=external with a \
                 matching local ssh_identity_file to use it with a manually managed key",
            ),
        },
    )
}

#[then("no instance is created")]
fn no_instance_created(run_context_result: &RunContextResult) -> Result<(), StepError> {
    let run_context = context(run_context_result)?;
    let creates = run_context.backend.instance_creates();
    if creates == 0 {
        Ok(())
    } else {
        Err(StepError::Assertion(format!(
            "expected zero instance creates, got {creates}"
        )))
    }
}

#[then("the instance is created exactly once")]
fn instance_created_once(run_context_result: &RunContextResult) -> Result<(), StepError> {
    let run_context = context(run_context_result)?;
    let creates = run_context.backend.instance_creates();
    if creates == 1 {
        Ok(())
    } else {
        Err(StepError::Assertion(format!(
            "expected one instance create, got {creates}"
        )))
    }
}

#[then("no teardown is attempted")]
fn no_teardown_attempted(run_context_result: &RunContextResult) -> Result<(), StepError> {
    let run_context = context(run_context_result)?;
    let destroys = run_context.backend.destroy_calls();
    if destroys == 0 {
        Ok(())
    } else {
        Err(StepError::Assertion(format!(
            "expected no destroy calls, got {destroys}"
        )))
    }
}

#[then("the project key status was queried for the requested project")]
fn status_queried_for_project(run_context_result: &RunContextResult) -> Result<(), StepError> {
    let run_context = context(run_context_result)?;
    let expected = run_context.request.project_id.clone();
    match run_context.backend.status_project() {
        Some(project) if project == expected => Ok(()),
        other => Err(StepError::Assertion(format!(
            "expected the project key status query to use {expected:?}, got {other:?}"
        ))),
    }
}

#[then("the project key status was not queried")]
fn status_not_queried(run_context_result: &RunContextResult) -> Result<(), StepError> {
    let run_context = context(run_context_result)?;
    let calls = run_context.backend.status_calls();
    if calls == 0 {
        Ok(())
    } else {
        Err(StepError::Assertion(format!(
            "expected zero project key status calls, got {calls}"
        )))
    }
}

#[then("the run error contains \"{fragment}\"")]
fn error_contains(
    run_context_result: &RunContextResult,
    fragment: String,
) -> Result<(), StepError> {
    assert_failure_contains(context(run_context_result)?, &fragment)
}

#[then("the run error does not claim the project has no keys")]
fn error_does_not_claim_no_keys(run_context_result: &RunContextResult) -> Result<(), StepError> {
    let run_context = context(run_context_result)?;
    let Some(RunResult::Failure(failure)) = &run_context.outcome else {
        return Err(StepError::Assertion(String::from("missing failure")));
    };
    if failure.message.contains("no project SSH key") {
        Err(StepError::Assertion(format!(
            "an unconfirmed listing must not claim no keys: {}",
            failure.message
        )))
    } else {
        Ok(())
    }
}

#[then("the ephemeral key directory is removed after teardown")]
fn key_directory_removed(run_context_result: &RunContextResult) -> Result<(), StepError> {
    let run_context = context(run_context_result)?;
    let Some(key_path) = run_context.ephemeral_key_path.as_ref() else {
        return Err(StepError::Assertion(String::from(
            "expected an ephemeral key path",
        )));
    };
    let Some(directory) = key_path.parent() else {
        return Err(StepError::Assertion(format!(
            "the ephemeral key path {key_path} has no parent directory"
        )));
    };
    if key_path.exists() {
        Err(StepError::Assertion(format!(
            "the ephemeral key {key_path} must be removed after teardown"
        )))
    } else if directory.exists() {
        Err(StepError::Assertion(format!(
            "the ephemeral key directory {directory} must be removed after teardown"
        )))
    } else {
        Ok(())
    }
}

#[then("the created instance request carries the key-installation script")]
fn created_request_carries_script(run_context_result: &RunContextResult) -> Result<(), StepError> {
    let run_context = context(run_context_result)?;
    let request = run_context
        .backend
        .created_request()
        .ok_or_else(|| StepError::Assertion(String::from("expected a created request")))?;
    let user_data = request
        .cloud_init_user_data
        .as_deref()
        .ok_or_else(|| StepError::Assertion(String::from("expected key script user-data")))?;
    if user_data.starts_with("#!/bin/sh\nset -eu\n") {
        Ok(())
    } else {
        Err(StepError::Assertion(format!(
            "expected the key-installation script, got: {user_data}"
        )))
    }
}

/// Returns whether `user_data` is multipart user-data with the key script and
/// the cloud-config payload.
fn is_composed_multipart(user_data: &str) -> bool {
    user_data.starts_with("Content-Type: multipart/mixed; boundary=")
        && user_data.contains("00-mriya-key.sh")
        && user_data.contains("packages:\n  - jq")
}

#[then("the created instance request carries composed multipart user-data")]
fn created_request_carries_multipart(
    run_context_result: &RunContextResult,
) -> Result<(), StepError> {
    let run_context = context(run_context_result)?;
    let request = run_context
        .backend
        .created_request()
        .ok_or_else(|| StepError::Assertion(String::from("expected a created request")))?;
    let user_data = request
        .cloud_init_user_data
        .as_deref()
        .ok_or_else(|| StepError::Assertion(String::from("expected composed user-data")))?;
    if is_composed_multipart(user_data) {
        Ok(())
    } else {
        Err(StepError::Assertion(format!(
            "expected multipart key script and payload, got: {user_data}"
        )))
    }
}
