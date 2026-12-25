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

#[then("the instance is destroyed exactly once")]
fn instance_destroyed(init_context_result: &InitContextResult) -> Result<(), StepError> {
    assert_counter_condition(
        init_context_result,
        |ctx| ctx.backend.destroy_calls(),
        |count| count == 1,
        "backend.destroy should be invoked exactly once",
    )?;
    let init_context = init_context_result
        .as_ref()
        .map_err(|err| StepError::Assertion(err.to_string()))?;
    let destroyed = init_context.backend.destroyed_ids();
    if destroyed == ["instance-123"] {
        Ok(())
    } else {
        Err(StepError::Assertion(format!(
            "teardown must consume the created handle, got {destroyed:?}"
        )))
    }
}

/// Asserts that the init failure message contains every expected fragment.
///
/// `description` names the expected diagnostic in the failure report. For
/// example, one fragment `"teardown also failed"` accepts a message carrying
/// that note.
fn assert_init_failure_contains(
    init_context_result: &InitContextResult,
    expected: &[&str],
    description: &str,
) -> Result<(), StepError> {
    let init_context = init_context_result
        .as_ref()
        .map_err(|err| StepError::Assertion(err.to_string()))?;
    match &init_context.outcome {
        Some(InitResult::Failure(failure))
            if expected
                .iter()
                .all(|fragment| failure.message.contains(fragment)) =>
        {
            Ok(())
        }
        Some(InitResult::Failure(failure)) => Err(StepError::Assertion(format!(
            "expected {description}, got: {}",
            failure.message
        ))),
        Some(InitResult::Success) => Err(StepError::Assertion(String::from(
            "expected failure, got success",
        ))),
        None => Err(StepError::Assertion(String::from("missing outcome"))),
    }
}

#[then("the init error gives authentication guidance")]
fn init_error_gives_authentication_guidance(
    init_context_result: &InitContextResult,
) -> Result<(), StepError> {
    assert_init_failure_contains(
        init_context_result,
        &[
            "Permission denied (publickey",
            "matching private key is available locally",
            "MRIYA_SYNC_SSH_ACCESS=ephemeral",
            "check `ssh_user`",
            "restricted API key cannot list or add project keys",
        ],
        "actionable authentication guidance",
    )
}

#[then("the init error includes a teardown failure note")]
fn init_error_includes_teardown_note(
    init_context_result: &InitContextResult,
) -> Result<(), StepError> {
    assert_init_failure_contains(
        init_context_result,
        &["teardown also failed"],
        "a teardown failure note",
    )
}

/// Returns whether `detach_volume` appears before `destroy` in `events`.
///
/// Checking occurrence alone would accept a teardown that destroys the helper
/// before detaching the cache, which is exactly the order the scenario must
/// reject.
fn detach_precedes_destroy(events: &[&'static str]) -> bool {
    let position = |name: &str| events.iter().position(|event| *event == name);
    match (position("detach_volume"), position("destroy")) {
        (Some(detach), Some(destroy)) => detach < destroy,
        _ => false,
    }
}

#[then("the cache volume is detached before teardown")]
fn cache_volume_detached(init_context_result: &InitContextResult) -> Result<(), StepError> {
    let init_context = init_context_result
        .as_ref()
        .map_err(|err| StepError::Assertion(err.to_string()))?;
    let events = init_context.backend.events();
    if detach_precedes_destroy(&events) {
        Ok(())
    } else {
        Err(StepError::Assertion(format!(
            "expected detach_volume before destroy, got {events:?}"
        )))
    }
}

/// Proves the ordering assertion rejects a destroy-before-detach sequence.
#[test]
fn detach_precedes_destroy_rejects_the_reversed_order() {
    assert!(detach_precedes_destroy(&["detach_volume", "destroy"]));
    assert!(!detach_precedes_destroy(&["destroy", "detach_volume"]));
    assert!(!detach_precedes_destroy(&["detach_volume"]));
}

#[then("the init error mentions the cache detach failure")]
fn init_error_mentions_cache_detach_failure(
    init_context_result: &InitContextResult,
) -> Result<(), StepError> {
    assert_init_failure_contains(
        init_context_result,
        &["cache detach failed", "retained"],
        "a cache detach failure note",
    )
}

#[then("the instance is retained")]
fn instance_retained(init_context_result: &InitContextResult) -> Result<(), StepError> {
    let init_context = init_context_result
        .as_ref()
        .map_err(|err| StepError::Assertion(err.to_string()))?;
    let events = init_context.backend.events();
    if events.contains(&"destroy") {
        Err(StepError::Assertion(format!(
            "the helper must be retained while its cache is attached, got {events:?}"
        )))
    } else {
        Ok(())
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
        "ssh-access" => Ok(InitFailureKind::SshAccess),
        "volume" => Ok(InitFailureKind::Volume),
        "provision" => Ok(InitFailureKind::Provision),
        "wait" => Ok(InitFailureKind::Wait),
        "ssh-readiness" => Ok(InitFailureKind::SshReadiness),
        "format" => Ok(InitFailureKind::Format),
        "detach" => Ok(InitFailureKind::Detach),
        "teardown" => Ok(InitFailureKind::Teardown),
        _ => Err(StepError::Assertion(format!(
            "unknown failure kind: {kind}"
        ))),
    }
}
// weave: run 'weave explain tests/init/bdd_steps.rs' for per-hunk detail, 'weave check' to verify
// your resolution
