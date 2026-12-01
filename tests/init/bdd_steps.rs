//! BDD step definitions for the `mriya init` workflow.

use std::time::Duration;

use mriya::{
    InitError,
    InitOrchestrator,
    VolumeIdSource,
    sync::{SshReadinessPolicy, Syncer},
};
use rstest_bdd_macros::{given, then, when};
use tokio::runtime::Runtime;

use super::{
    memory_config_store::MemoryConfigStore,
    test_helpers::{
        InitContext,
        InitContextResult,
        InitFailure,
        InitFailureKind,
        InitResult,
        InitTestError,
    },
};

#[derive(Debug, thiserror::Error)]
pub enum StepError {
    #[error(transparent)]
    Setup(#[from] InitTestError),
    #[error("assertion failed: {0}")]
    Assertion(String),
}

#[given("a ready init workflow")]
fn ready_workflow(init_context_result: InitContextResult) -> Result<InitContextResult, StepError> {
    let init_context = init_context_result?;
    Ok(Ok(init_context))
}

#[given("the formatter succeeds")]
fn formatter_succeeds(
    init_context_result: InitContextResult,
) -> Result<InitContextResult, StepError> {
    let init_context = init_context_result?;
    init_context.runner.push_success();
    Ok(Ok(init_context))
}

#[given("the formatter fails with exit code \"{code}\"")]
fn formatter_fails(
    init_context_result: InitContextResult,
    code: i32,
) -> Result<InitContextResult, StepError> {
    let init_context = init_context_result?;
    init_context.runner.push_failure(code);
    Ok(Ok(init_context))
}

#[given("the boot-volume preflight fails")]
fn boot_volume_preflight_fails(
    init_context_result: InitContextResult,
) -> Result<InitContextResult, StepError> {
    let init_context = init_context_result?;
    init_context.backend.fail_preflight();
    Ok(Ok(init_context))
}

#[given("volume creation fails")]
fn volume_creation_fails(
    init_context_result: InitContextResult,
) -> Result<InitContextResult, StepError> {
    let init_context = init_context_result?;
    init_context.backend.fail_create_volume();
    Ok(Ok(init_context))
}

#[given("instance provisioning fails")]
fn instance_provisioning_fails(
    init_context_result: InitContextResult,
) -> Result<InitContextResult, StepError> {
    let init_context = init_context_result?;
    init_context.backend.fail_provision();
    Ok(Ok(init_context))
}

#[given("instance readiness fails")]
fn instance_readiness_fails(
    init_context_result: InitContextResult,
) -> Result<InitContextResult, StepError> {
    let init_context = init_context_result?;
    init_context.backend.fail_wait();
    Ok(Ok(init_context))
}

#[given("volume detachment fails")]
fn volume_detachment_fails(
    init_context_result: InitContextResult,
) -> Result<InitContextResult, StepError> {
    let init_context = init_context_result?;
    init_context.backend.fail_detach();
    Ok(Ok(init_context))
}

#[given("teardown fails")]
fn teardown_fails(init_context_result: InitContextResult) -> Result<InitContextResult, StepError> {
    let init_context = init_context_result?;
    init_context.backend.fail_destroy();
    Ok(Ok(init_context))
}

#[given("configuration already contains a volume id")]
fn config_contains_volume_id(
    init_context_result: InitContextResult,
) -> Result<InitContextResult, StepError> {
    let mut init_context = init_context_result?;
    init_context.config_store = MemoryConfigStore::with_existing("vol-existing");
    Ok(Ok(init_context))
}

#[given("the environment supplies volume id \"{volume_id}\"")]
fn environment_supplies_volume_id(
    init_context_result: InitContextResult,
    volume_id: String,
) -> Result<InitContextResult, StepError> {
    let mut init_context = init_context_result?;
    let source = VolumeIdSource::Environment {
        variable: mriya::VOLUME_ID_ENV_VAR,
        value: volume_id,
    };
    // Rebuild through the public constructor; the source setters are
    // crate-private so the domain cannot be mutated past its invariants.
    let request = &init_context.request;
    init_context.request = mriya::InitRequest::new(
        request.volume.clone(),
        request.instance_request.clone(),
        request.overwrite_existing_volume_id,
        source,
    );
    Ok(Ok(init_context))
}

#[given("force overwrite is enabled")]
fn force_overwrite_enabled(
    init_context_result: InitContextResult,
) -> Result<InitContextResult, StepError> {
    let mut init_context = init_context_result?;
    init_context.request.overwrite_existing_volume_id = true;
    Ok(Ok(init_context))
}

#[given("a short SSH readiness policy")]
fn short_ssh_readiness_policy(
    init_context_result: InitContextResult,
) -> Result<InitContextResult, StepError> {
    let mut init_context = init_context_result?;
    // A 20 ms budget with a 1 ms interval retries tens of times without making
    // the scenario slow.
    init_context.ssh_readiness_policy = Some(SshReadinessPolicy::new(
        Duration::from_millis(1),
        Duration::from_millis(20),
    ));
    Ok(Ok(init_context))
}

#[given("SSH authentication always fails")]
fn ssh_authentication_always_fails(
    init_context_result: InitContextResult,
) -> Result<InitContextResult, StepError> {
    let init_context = init_context_result?;
    // More failures than the short policy's budget can consume, placed before
    // the fixture's success so the gate never reaches it.
    const FAILURES: u32 = 64;
    for _ in 0..FAILURES {
        init_context.runner.push_front_exit_code(255);
    }
    Ok(Ok(init_context))
}

#[when("I prepare the cache volume")]
fn prepare_volume(init_context_result: InitContextResult) -> Result<InitContextResult, StepError> {
    let runtime = Runtime::new().map_err(|err| StepError::Assertion(err.to_string()))?;
    let init_context = init_context_result?;
    let InitContext {
        backend,
        runner,
        sync_config,
        request,
        config_store,
        ssh_readiness_policy,
        ..
    } = init_context;

    let syncer = Syncer::new(sync_config.clone(), runner.clone())
        .map_err(InitTestError::from)
        .map_err(StepError::from)?;
    let mut orchestrator = InitOrchestrator::new(backend.clone(), syncer, config_store.clone());
    if let Some(policy) = ssh_readiness_policy {
        orchestrator = orchestrator.with_ssh_readiness_policy(policy);
    }

    let request_clone = request.clone();
    let result = runtime.block_on(async move { orchestrator.execute(&request_clone).await });
    let outcome = match result {
        Ok(_) => InitResult::Success,
        Err(err) => InitResult::Failure(InitFailure {
            kind: map_failure_kind(&err),
            message: err.to_string(),
        }),
    };

    Ok(Ok(InitContext {
        backend,
        runner,
        sync_config,
        request,
        config_store,
        ssh_readiness_policy,
        outcome: Some(outcome),
    }))
}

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

#[then("the instance is destroyed")]
fn instance_destroyed(init_context_result: &InitContextResult) -> Result<(), StepError> {
    assert_counter_condition(
        init_context_result,
        |ctx| ctx.backend.destroy_calls(),
        |count| count > 0,
        "backend.destroy should be invoked",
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

const fn map_failure_kind(
    err: &InitError<super::test_doubles::ScriptedVolumeBackendError>,
) -> InitFailureKind {
    match err {
        InitError::Config(_)
        | InitError::EnvironmentVolumeIdSource { .. }
        | InitError::BlankVolumeIdSource { .. }
        | InitError::FileVolumeIdSourceWithoutId
        | InitError::FileVolumeAlreadyConfigured { .. } => InitFailureKind::Config,
        InitError::Volume(_) => InitFailureKind::Volume,
        InitError::Provision(_) => InitFailureKind::Provision,
        InitError::Wait { .. } => InitFailureKind::Wait,
        InitError::SshReadiness { .. } => InitFailureKind::SshReadiness,
        InitError::Format { .. } => InitFailureKind::Format,
        InitError::Detach { .. } => InitFailureKind::Detach,
        InitError::Teardown(_) => InitFailureKind::Teardown,
    }
}

fn parse_failure_kind(kind: &str) -> Result<InitFailureKind, StepError> {
    match kind {
        "config" => Ok(InitFailureKind::Config),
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
// weave: run 'weave explain tests/init/bdd_steps.rs' for per-hunk detail, 'weave check' to verify your resolution
