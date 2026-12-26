//! Tests for refusing to replace a legacy cache volume without migration.

use mriya::{
    InitError,
    InitOrchestrator,
    VolumeConfigError,
    sync::Syncer,
    test_support::ScriptedRunner,
};

use super::{
    config_store_double::MemoryConfigStore,
    test_doubles::ScriptedVolumeBackendError,
    test_helpers::{InitContext, build_init_context},
};

/// Canonical identifier used for the configured legacy volume.
const LEGACY_ID: &str = "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee";

/// A formatted-volume report, so the success case can finish.
const FORMATTED: &str = "MRIYA_CACHE_STATUS=formatted DEVICE=/dev/sdb PATH=/mriya\n";

/// Runs one init with the context's backend and `store`.
fn run(
    context: &InitContext,
    store: &MemoryConfigStore,
) -> Result<(), InitError<ScriptedVolumeBackendError>> {
    let runner = ScriptedRunner::new();
    runner.push_success();
    runner.push_output(Some(0), FORMATTED, "");
    let syncer = Syncer::new(context.sync_config.clone(), runner)
        .expect("the fixture sync config should build a syncer");
    let backend = context.backend.clone();
    let request = context.request.clone();
    let orchestrator = InitOrchestrator::new(backend, syncer, store.clone());
    let runtime = tokio::runtime::Runtime::new().expect("a runtime");
    runtime.block_on(async { orchestrator.execute(&request).await })?;
    Ok(())
}

/// Builds a context whose request will overwrite the configured file ID.
fn context() -> InitContext {
    let mut context = build_init_context().expect("the init fixture should build");
    context.request.overwrite_existing_volume_id = true;
    context
}

/// Asserts the legacy refusal names the legacy volume.
fn assert_legacy_refusal(error: &InitError<ScriptedVolumeBackendError>) {
    let InitError::LegacyVolumeConfigured { volume_id } = error else {
        panic!("expected a legacy-volume refusal, got {error:?}");
    };
    assert_eq!(volume_id, LEGACY_ID);
}

#[cfg(unix)]
#[test]
fn a_forced_init_refuses_a_legacy_file_volume() {
    let context = context();
    context.backend.with_legacy_volume();
    let store = MemoryConfigStore::with_existing(LEGACY_ID);

    let error = run(&context, &store).expect_err("a legacy volume must be refused");
    assert_legacy_refusal(&error);
    assert_eq!(
        context.backend.create_volume_calls(),
        0,
        "no replacement may be created"
    );
}

#[cfg(unix)]
#[test]
fn a_preflight_symlink_refusal_allocates_nothing() {
    let context = context();
    let store = MemoryConfigStore::new().with_symlinked_target();

    let error = run(&context, &store).expect_err("a symlinked target must be refused");
    assert!(
        matches!(
            error,
            InitError::Config(VolumeConfigError::Symlinked { .. })
        ),
        "a symlinked target must fail before allocation: {error:?}"
    );
    assert_eq!(
        context.backend.create_volume_calls(),
        0,
        "preflight must run before any volume is created"
    );
    assert_eq!(
        context.backend.preflight_calls(),
        0,
        "preflight must run before the boot-plan provider call"
    );
}

#[test]
fn an_unforced_init_keeps_the_offline_configured_id_refusal() {
    let mut context = context();
    context.request.overwrite_existing_volume_id = false;
    context.backend.with_legacy_volume();
    let store = MemoryConfigStore::with_existing(LEGACY_ID);

    let error = run(&context, &store).expect_err("a configured ID must be refused");
    let InitError::Config(VolumeConfigError::AlreadyConfigured { volume_id }) = error else {
        panic!("expected the configured-ID refusal, got {error:?}");
    };
    assert_eq!(volume_id, LEGACY_ID);
}

#[test]
fn a_forced_init_refuses_a_legacy_environment_volume() {
    let mut context = context();
    let request = &context.request;
    context.request = mriya::InitRequest::new(
        request.volume.clone(),
        request.instance_request.clone(),
        true,
        mriya::VolumeIdSource::Environment {
            variable: mriya::VOLUME_ID_ENV_VAR,
            value: String::from(LEGACY_ID),
        },
    );
    context.backend.with_legacy_volume();
    let store = MemoryConfigStore::new();

    let error = run(&context, &store).expect_err("an environment ID must be refused");
    assert!(
        matches!(error, InitError::EnvironmentVolumeIdSource { .. }),
        "an environment-supplied ID is refused before any lookup: {error:?}"
    );
    assert_eq!(
        context.backend.create_volume_calls(),
        0,
        "no replacement may be created"
    );
}

#[cfg(unix)]
#[test]
fn a_failed_legacy_lookup_is_not_read_as_safe_to_replace() {
    let context = context();
    context.backend.fail_volume_lookup();
    let store = MemoryConfigStore::with_existing(LEGACY_ID);

    let error = run(&context, &store).expect_err("an unreadable volume must be refused");
    assert!(
        matches!(error, InitError::VolumeLookup { .. }),
        "the lookup failure must surface: {error:?}"
    );
    assert_eq!(context.backend.create_volume_calls(), 0);
}

#[cfg(unix)]
#[test]
fn a_forced_init_replaces_a_supported_volume() {
    let context = context();
    let store = MemoryConfigStore::with_existing(LEGACY_ID);

    run(&context, &store).expect("an sbs volume may be replaced with --force");
    assert_eq!(context.backend.create_volume_calls(), 1);
    assert_eq!(store.write_calls(), 1);
}

#[cfg(unix)]
#[test]
fn a_non_durable_write_keeps_the_created_volume() {
    // A file that was renamed but not flushed may already name the new volume,
    // so deleting the volume would leave a stale identifier pointing at
    // nothing. The write error is surfaced instead of rolling back.
    let context = context();
    let store = MemoryConfigStore::new();
    store.fail_not_durable();
    let error = run(&context, &store).expect_err("an unflushed write must fail");
    assert!(
        matches!(error, InitError::ConfigUnconfirmed { .. }),
        "{error:?}"
    );
    assert_eq!(
        context.backend.delete_volume_calls(),
        0,
        "the created volume must not be rolled back after a non-durable write"
    );
}

/// A forced init on a platform without an advisory file lock refuses before
/// allocating, after the source guards and before any provider call.
#[cfg(not(unix))]
#[test]
fn a_forced_init_is_refused_before_allocation_without_a_lock() {
    let context = context();
    let store = MemoryConfigStore::with_existing(LEGACY_ID);

    let error = run(&context, &store).expect_err("a forced write needs a lock");
    assert!(
        matches!(error, InitError::ForcedWriteUnsupported),
        "unexpected refusal: {error:?}"
    );
    assert_eq!(
        context.backend.create_volume_calls(),
        0,
        "no replacement may be created"
    );
    assert_eq!(
        context.backend.preflight_calls(),
        0,
        "the forced-write refusal must precede provider calls"
    );
}
