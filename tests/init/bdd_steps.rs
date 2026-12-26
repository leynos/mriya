//! BDD step definitions for the `mriya init` workflow.

use std::time::Duration;

use mriya::{
    AccessReadiness,
    AllocationScope,
    Cancellation,
    InitError,
    InitErrorKind,
    InitOrchestrator,
    ResourceLedger,
    VolumeIdSource,
    sync::Syncer,
};
use rstest_bdd_macros::{given, when};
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
use crate::ssh_access_support::access_env;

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

#[given("cleanup fails")]
fn cleanup_fails(init_context_result: InitContextResult) -> Result<InitContextResult, StepError> {
    let init_context = init_context_result?;
    init_context.backend.fail_cleanup();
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

#[given("the configuration write fails")]
fn configuration_write_fails(
    init_context_result: InitContextResult,
) -> Result<InitContextResult, StepError> {
    let init_context = init_context_result?;
    init_context.config_store.fail_write();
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
    init_context.access_readiness = Some(AccessReadiness::new(Duration::from_millis(20)));
    Ok(Ok(init_context))
}

#[given("SSH authentication is refused with a publickey denial")]
fn ssh_authentication_publickey_denied(
    init_context_result: InitContextResult,
) -> Result<InitContextResult, StepError> {
    let init_context = init_context_result?;
    const FAILURES: u32 = 64;
    for _ in 0..FAILURES {
        init_context
            .runner
            .push_front_output(Some(255), "", "Permission denied (publickey).\n");
    }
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
    let init_context = init_context_result?;
    let syncer = Syncer::new(
        init_context.sync_config.clone(),
        init_context.runner.clone(),
    )
    .map_err(InitTestError::from)
    .map_err(StepError::from)?;
    execute_init(init_context, syncer, false)
}

/// Runs the init orchestrator over `init_context` with `syncer` and records the
/// outcome on the returned context.
///
/// Shared by the ordinary preparation step and the prepared-SSH-access step,
/// so both paths assert against the same failure mapping and context shape.
/// `ssh_access_checked` marks a caller whose gated preparation already queried
/// the project key status, so the orchestrator does not repeat the query.
pub(super) fn execute_init(
    init_context: InitContext,
    syncer: Syncer<mriya::test_support::ScriptedRunner>,
    ssh_access_checked: bool,
) -> Result<InitContextResult, StepError> {
    let runtime = Runtime::new().map_err(|err| StepError::Assertion(err.to_string()))?;
    let InitContext {
        backend,
        runner,
        sync_config,
        request,
        config_store,
        access_readiness,
        key_generation_fails,
        ephemeral_key_path,
        identity_home,
        identity_home_tmp,
        workspace,
        workspace_tmp,
        ..
    } = init_context;

    let mut orchestrator = InitOrchestrator::new(backend.clone(), syncer, config_store.clone())
        .with_env(access_env(&identity_home));
    if let Some(readiness) = access_readiness {
        orchestrator = orchestrator.with_ssh_readiness_policy(readiness);
    }
    if ssh_access_checked {
        orchestrator = orchestrator.with_ssh_access_checked();
    }

    let request_clone = request.clone();
    let ledger = ResourceLedger::in_memory(AllocationScope::new(
        request_clone.volume.zone.clone(),
        request_clone.volume.project_id.clone(),
    ));
    let cancellation = Cancellation::never();
    let result = runtime.block_on(async move {
        orchestrator
            .execute(&request_clone, &ledger, &cancellation)
            .await
    });
    let outcome = match result {
        Ok(_) => InitResult::Success,
        Err(err) => InitResult::Failure(InitFailure {
            kind: map_failure_kind(&err),
            message: mriya::presentation::init::render_init_error(&err),
        }),
    };

    Ok(Ok(InitContext {
        backend,
        runner,
        sync_config,
        request,
        config_store,
        access_readiness,
        key_generation_fails,
        ephemeral_key_path,
        identity_home,
        identity_home_tmp,
        workspace,
        workspace_tmp,
        outcome: Some(outcome),
    }))
}

pub(super) const fn map_failure_kind(
    err: &InitError<super::test_doubles::ScriptedVolumeBackendError>,
) -> InitFailureKind {
    match err.kind() {
        InitErrorKind::Config => InitFailureKind::Config,
        InitErrorKind::SshAccess => InitFailureKind::SshAccess,
        InitErrorKind::Volume => InitFailureKind::Volume,
        InitErrorKind::Provision => InitFailureKind::Provision,
        InitErrorKind::Wait => InitFailureKind::Wait,
        InitErrorKind::SshReadiness => InitFailureKind::SshReadiness,
        InitErrorKind::Format => InitFailureKind::Format,
        InitErrorKind::Cleanup | InitErrorKind::Cancelled | InitErrorKind::Ledger => {
            InitFailureKind::Cleanup
        }
    }
}
