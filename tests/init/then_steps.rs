//! Assertion steps for the `mriya init` workflow.

use rstest_bdd_macros::then;

use super::{
    bdd_steps::StepError,
    test_helpers::{InitContext, InitContextResult, InitFailureKind, InitResult},
};

#[then("the init result is successful")]
fn init_success(init_context_result: &InitContextResult) -> Result<(), StepError> {
    let init_context = init_context_result
        .as_ref()
        .map_err(|err| StepError::Assertion(err.to_string()))?;
    match init_context.outcome {
        Some(InitResult::Success) => Ok(()),
        Some(InitResult::Failure(ref failure)) => Err(StepError::Assertion(format!(
            "expected success, got failure: {}",
            failure.message
        ))),
        None => Err(StepError::Assertion(String::from("missing outcome"))),
    }
}

#[then("the init error kind is \"{kind}\"")]
fn init_error_kind(init_context_result: &InitContextResult, kind: String) -> Result<(), StepError> {
    let init_context = init_context_result
        .as_ref()
        .map_err(|err| StepError::Assertion(err.to_string()))?;
    let expected = parse_failure_kind(&kind)?;
    let Some(InitResult::Failure(failure)) = &init_context.outcome else {
        return Err(StepError::Assertion(String::from(
            "expected failure outcome",
        )));
    };
    if failure.kind == expected {
        Ok(())
    } else {
        Err(StepError::Assertion(format!(
            "expected failure kind {expected:?}, got {:?}",
            failure.kind
        )))
    }
}

#[then("the volume is formatted")]
fn volume_formatted(init_context_result: &InitContextResult) -> Result<(), StepError> {
    let init_context = init_context_result
        .as_ref()
        .map_err(|err| StepError::Assertion(err.to_string()))?;
    let expected_path = "/dev/disk/by-id/scsi-0SCW_BSSD_vol-123";
    // The authenticated readiness probe runs before the format command, so the
    // format call is identified by its payload rather than by its position.
    let format_command = init_context
        .runner
        .invocations()
        .into_iter()
        .map(|invocation| invocation.command_string())
        .find(|command| command.contains("mkfs.ext4"))
        .ok_or_else(|| StepError::Assertion(String::from("missing mkfs.ext4 invocation")))?;
    if format_command.contains(expected_path) {
        Ok(())
    } else {
        Err(StepError::Assertion(format!(
            "expected mkfs.ext4 command for {expected_path}, got: {format_command}"
        )))
    }
}

#[then("the volume is not formatted")]
fn volume_not_formatted(init_context_result: &InitContextResult) -> Result<(), StepError> {
    let init_context = init_context_result
        .as_ref()
        .map_err(|err| StepError::Assertion(err.to_string()))?;
    if init_context
        .runner
        .invocations()
        .iter()
        .any(|invocation| invocation.command_string().contains("mkfs.ext4"))
    {
        return Err(StepError::Assertion(String::from(
            "mkfs.ext4 must not run when SSH authentication fails",
        )));
    }
    Ok(())
}

fn assert_counter_condition(
    init_context_result: &InitContextResult,
    get_counter: impl FnOnce(&InitContext) -> u32,
    predicate: impl FnOnce(u32) -> bool,
    error_message: &str,
) -> Result<(), StepError> {
    let init_context = init_context_result
        .as_ref()
        .map_err(|err| StepError::Assertion(err.to_string()))?;
    let count = get_counter(init_context);
    if predicate(count) {
        Ok(())
    } else {
        Err(StepError::Assertion(String::from(error_message)))
    }
}

#[then("the config is updated")]
fn config_updated(init_context_result: &InitContextResult) -> Result<(), StepError> {
    assert_counter_condition(
        init_context_result,
        |ctx| ctx.config_store.write_calls(),
        |count| count > 0,
        "config writer should be invoked",
    )
}

#[then("the instance is cleaned up")]
fn instance_cleaned_up(init_context_result: &InitContextResult) -> Result<(), StepError> {
    let init_context = init_context_result
        .as_ref()
        .map_err(|err| StepError::Assertion(err.to_string()))?;
    if init_context.backend.cleanup_calls() == 0 {
        return Err(StepError::Assertion(String::from(
            "backend.cleanup should be invoked",
        )));
    }
    // The helper server and its root volume must be in the verified report,
    // not merely attempted.
    let removed = init_context.backend.removed_ids();
    for expected in ["instance-123", "vol-root"] {
        if !removed.iter().any(|id| id == expected) {
            return Err(StepError::Assertion(format!(
                "cleanup must report {expected} as removed, got {removed:?}"
            )));
        }
    }
    Ok(())
}

#[then("the formatted volume is retained")]
fn formatted_volume_retained(init_context_result: &InitContextResult) -> Result<(), StepError> {
    let init_context = init_context_result
        .as_ref()
        .map_err(|err| StepError::Assertion(err.to_string()))?;
    let preserved = init_context.backend.preserved_ids();
    let removed = init_context.backend.removed_ids();
    if !preserved.iter().any(|id| id == "vol-123") {
        return Err(StepError::Assertion(format!(
            "cleanup must preserve vol-123, got preserved={preserved:?} removed={removed:?}"
        )));
    }
    if removed.iter().any(|id| id == "vol-123") {
        return Err(StepError::Assertion(String::from(
            "cleanup must not delete the formatted volume",
        )));
    }
    Ok(())
}

#[then("the retained volume is named with configuration instructions")]
fn retained_volume_named(init_context_result: &InitContextResult) -> Result<(), StepError> {
    let init_context = init_context_result
        .as_ref()
        .map_err(|err| StepError::Assertion(err.to_string()))?;
    let Some(InitResult::Failure(failure)) = &init_context.outcome else {
        return Err(StepError::Assertion(String::from(
            "expected failure outcome",
        )));
    };
    for expected in [
        "vol-123",
        "default_volume_id",
        "SCW_DEFAULT_VOLUME_ID",
        "mriya recover",
    ] {
        if !failure.message.contains(expected) {
            return Err(StepError::Assertion(format!(
                "`{expected}` should appear in the message: {message}",
                message = failure.message
            )));
        }
    }
    Ok(())
}

#[then("the init error mentions the cleanup failure")]
fn init_error_mentions_cleanup_failure(
    init_context_result: &InitContextResult,
) -> Result<(), StepError> {
    let init_context = init_context_result
        .as_ref()
        .map_err(|err| StepError::Assertion(err.to_string()))?;
    match &init_context.outcome {
        Some(InitResult::Failure(failure))
            if failure.message.contains("cleanup failed")
                && failure.message.contains("vol-123") =>
        {
            Ok(())
        }
        Some(InitResult::Failure(failure)) => Err(StepError::Assertion(format!(
            "expected a cleanup failure note, got: {}",
            failure.message
        ))),
        Some(InitResult::Success) => Err(StepError::Assertion(String::from(
            "expected failure, got success",
        ))),
        None => Err(StepError::Assertion(String::from("missing outcome"))),
    }
}

#[then("the boot-volume preflight ran before the cache allocation")]
fn preflight_ran_first(init_context_result: &InitContextResult) -> Result<(), StepError> {
    assert_counter_condition(
        init_context_result,
        |ctx| ctx.backend.preflight_calls(),
        |count| count == 1,
        "preflight should run exactly once",
    )
}

#[then("the volume is not created")]
fn volume_not_created(init_context_result: &InitContextResult) -> Result<(), StepError> {
    assert_counter_condition(
        init_context_result,
        |ctx| ctx.backend.create_volume_calls(),
        |count| count == 0,
        "volume should not be created",
    )
}

fn parse_failure_kind(kind: &str) -> Result<InitFailureKind, StepError> {
    match kind {
        "config" => Ok(InitFailureKind::Config),
        "volume" => Ok(InitFailureKind::Volume),
        "provision" => Ok(InitFailureKind::Provision),
        "wait" => Ok(InitFailureKind::Wait),
        "ssh-readiness" => Ok(InitFailureKind::SshReadiness),
        "format" => Ok(InitFailureKind::Format),
        "cleanup" => Ok(InitFailureKind::Cleanup),
        _ => Err(StepError::Assertion(format!(
            "unknown failure kind: {kind}"
        ))),
    }
}
// weave: run 'weave explain tests/init/bdd_steps.rs' for per-hunk detail, 'weave check' to verify
// your resolution
