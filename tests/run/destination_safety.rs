//! Regression tests for recorded-run destination safety.
//!
//! A staged run sends the tree with `--delete`. If its destination equals or
//! nests inside the cache mount, or reaches the mount through a remote
//! symlink, the exact transfer would delete retained cache files. Each case
//! asserts the run is refused before the mount and the transfer start.

use mriya::{
    ManifestMode,
    RequestRecord,
    RunError,
    RunInputs,
    RunManifest,
    RunOrchestrator,
    RunRecorder,
    RunStatus,
    sync::Syncer,
    test_support::ScriptedRunner,
};

use super::{
    test_doubles::{ScriptedBackend, ScriptedBackendError},
    test_helpers::build_run_context,
};

/// Builds an orchestrator whose staged destination and cache mount are the
/// supplied values, over the scripted doubles.
fn orchestrator(
    remote_path: &str,
    volume_mount_path: &str,
) -> (
    RunOrchestrator<ScriptedBackend, ScriptedRunner>,
    ScriptedRunner,
    ScriptedBackend,
    mriya::InstanceRequest,
    camino::Utf8PathBuf,
    std::sync::Arc<tempfile::TempDir>,
) {
    let mut context = build_run_context().expect("the run fixture should build");
    context.request.volume_id = Some(String::from("vol-cache"));
    context.sync_config.remote_path = remote_path.to_owned();
    context.sync_config.volume_mount_path = volume_mount_path.to_owned();
    let runner = ScriptedRunner::new();
    runner.push_success(); // authenticated readiness probe
    let syncer = Syncer::new(context.sync_config.clone(), runner.clone())
        .expect("the sync configuration should validate");
    let backend = context.backend.clone();
    let orchestrator = RunOrchestrator::new(backend.clone(), syncer);
    (
        orchestrator,
        runner,
        backend,
        context.request,
        context.source,
        context.source_tmp,
    )
}

/// Runs a staged transfer to the orchestrator's configured destination.
fn run_staged(
    orchestrator: &RunOrchestrator<ScriptedBackend, ScriptedRunner>,
    request: &mriya::InstanceRequest,
    source: &camino::Utf8Path,
) -> Result<mriya::RemoteCommandOutput, RunError<super::test_doubles::ScriptedBackendError>> {
    let ledger = mriya::ResourceLedger::in_memory(mriya::AllocationScope::new(
        request.zone.clone(),
        request.project_id.clone(),
    ));
    let cancellation = mriya::Cancellation::never();
    let runtime = tokio::runtime::Runtime::new().expect("the async runtime should start");
    runtime.block_on(orchestrator.execute_inputs(&RunInputs {
        request,
        ledger: &ledger,
        source: source.into(),
        remote_command: "echo ok",
        cancellation: &cancellation,
        staged: true,
    }))
}

/// Reports whether any invocation ran the cache mount.
fn mount_ran(runner: &ScriptedRunner) -> bool {
    runner.invocations().iter().any(|invocation| {
        invocation
            .args
            .iter()
            .any(|arg| arg.to_string_lossy().contains("mount /dev/vdb"))
    })
}

/// Reports whether any invocation ran rsync.
fn transfer_ran(runner: &ScriptedRunner) -> bool {
    runner
        .invocations()
        .iter()
        .any(|invocation| invocation.program == "rsync")
}

/// What a destination-refusal assertion expects the run to have reached.
#[derive(Clone, Copy)]
enum RefusalPoint {
    /// Refused by the lexical check before provisioning: nothing was created.
    Lexical,
    /// Refused by the guest resolution before the mount: its instance is torn
    /// down.
    GuestBeforeMount,
    /// Refused by the guest resolution after the mount and before the
    /// transfer: its instance is torn down.
    GuestAfterMount,
}

/// Asserts the run was refused at the expected point with no transfer.
fn assert_refused_at(
    point: RefusalPoint,
    runner: &ScriptedRunner,
    backend: &ScriptedBackend,
    result: &Result<mriya::RemoteCommandOutput, RunError<ScriptedBackendError>>,
) {
    assert!(
        matches!(result, Err(RunError::InvalidDestination { .. })),
        "an unsafe destination must be refused, got {result:?}"
    );
    let invocations = runner.invocations();
    let expected_mount = matches!(point, RefusalPoint::GuestAfterMount);
    assert_eq!(
        mount_ran(runner),
        expected_mount,
        "the cache mount must have run only after a post-mount revalidation: {invocations:?}"
    );
    assert!(
        !transfer_ran(runner),
        "no transfer may run: {invocations:?}"
    );
    let expected_destroys = u32::from(!matches!(point, RefusalPoint::Lexical));
    assert_eq!(
        backend.destroy_calls(),
        expected_destroys,
        "a lexical refusal creates nothing; a guest refusal tears down its instance"
    );
}

#[test]
fn equal_remote_path_and_mount_are_refused_before_the_mount() {
    let (orchestrator, runner, backend, request, source, _source_tmp) =
        orchestrator("/mriya", "/mriya");

    let result = run_staged(&orchestrator, &request, &source);

    assert_refused_at(RefusalPoint::Lexical, &runner, &backend, &result);
}

#[test]
fn a_destination_nested_in_the_mount_is_refused_before_the_mount() {
    let (orchestrator, runner, backend, request, source, _source_tmp) =
        orchestrator("/mriya/baseline", "/mriya");

    let result = run_staged(&orchestrator, &request, &source);

    assert_refused_at(RefusalPoint::Lexical, &runner, &backend, &result);
}

#[test]
fn a_parent_component_reaching_the_mount_is_refused_before_the_mount() {
    let (orchestrator, runner, backend, request, source, _source_tmp) =
        orchestrator("/tmp/../mriya/baseline", "/mriya");

    let result = run_staged(&orchestrator, &request, &source);

    assert_refused_at(RefusalPoint::Lexical, &runner, &backend, &result);
}

#[test]
fn a_symlink_resolved_destination_in_the_mount_is_refused_before_the_mount() {
    let (orchestrator, runner, backend, request, source, _source_tmp) =
        orchestrator("/work", "/mriya");
    // The guest resolves `/work` through a symlink to `/mriya/baseline`.
    runner.push_output(Some(0), "/mriya/baseline\0/mriya\0", "");

    let result = run_staged(&orchestrator, &request, &source);

    assert_refused_at(RefusalPoint::GuestBeforeMount, &runner, &backend, &result);
}

#[test]
fn an_unresolvable_destination_is_refused_before_the_mount() {
    let (orchestrator, runner, backend, request, source, _source_tmp) =
        orchestrator("/work", "/mriya");
    runner.push_output(Some(1), "", "realpath: cannot resolve\n");

    let result = run_staged(&orchestrator, &request, &source);

    assert_refused_at(RefusalPoint::GuestBeforeMount, &runner, &backend, &result);
}

#[test]
fn a_disjoint_destination_proceeds_to_mount_and_transfer() {
    let (orchestrator, runner, backend, request, source, _source_tmp) =
        orchestrator("/work", "/mriya");
    // resolved realpath before and after the mount, then mount, rsync, workload.
    runner.push_output(Some(0), "/work\0/mriya\0", "");
    runner.push_success();
    runner.push_output(Some(0), "/work\0/mriya\0", "");
    runner.push_success();
    runner.push_success();

    let output =
        run_staged(&orchestrator, &request, &source).expect("a disjoint destination must proceed");

    assert_eq!(output.exit_code, Some(0));
    let invocations = runner.invocations();
    assert!(
        invocations
            .iter()
            .any(|invocation| invocation.program == "rsync"),
        "the transfer must run: {invocations:?}"
    );
    assert_eq!(backend.destroy_calls(), 1);
}

#[test]
fn a_mount_that_changes_the_resolved_destination_is_refused_before_transfer() {
    let (orchestrator, runner, backend, request, source, _source_tmp) =
        orchestrator("/work", "/mriya");
    // Before the mount, `/work` resolves outside the cache; the mount then
    // makes the guest symlink resolve inside `/mriya`.
    runner.push_output(Some(0), "/work\0/mriya\0", "");
    runner.push_success();
    runner.push_output(Some(0), "/mriya/baseline\0/mriya\0", "");

    let result = run_staged(&orchestrator, &request, &source);

    assert_refused_at(RefusalPoint::GuestAfterMount, &runner, &backend, &result);
}

#[test]
fn a_path_resolution_deadline_stop_is_classified_as_expired() {
    let (orchestrator, runner, backend, request, source, _source_tmp) =
        orchestrator("/work", "/mriya");
    runner.push_error(mriya::sync::SyncError::DeadlineExceeded {
        program: String::from("ssh"),
        stop_note: String::new(),
    });

    let result = run_staged(&orchestrator, &request, &source);

    assert!(
        matches!(result, Err(RunError::Expired { .. })),
        "a deadline stop during path resolution must be an expiry: {result:?}"
    );
    assert!(!mount_ran(&runner), "the mount must not run after a stop");
    assert!(!transfer_ran(&runner), "no transfer may run after a stop");
    assert_eq!(
        backend.destroy_calls(),
        1,
        "a stopped resolution must still tear down its instance"
    );
}

#[test]
fn a_recorded_run_stopped_resolving_paths_records_expired_and_tears_down() {
    let mut context = build_run_context().expect("the run fixture should build");
    context.request.volume_id = Some(String::from("vol-cache"));
    context.sync_config.remote_path = String::from("/work");
    context.sync_config.volume_mount_path = String::from("/mriya");
    let runner = ScriptedRunner::new();
    runner.push_success(); // authenticated readiness probe
    // The host probe responds with facts.
    runner.push_output(
        Some(0),
        concat!(
            "cpu_model=Test CPU\n",
            "cpu_count=4\n",
            "kernel=6.1.0-test\n",
            "architecture=x86_64\n",
            "memory_kb=1024\n",
            "utc_clock=2026-12-24T15:00:00Z\n"
        ),
        "",
    );
    runner.push_error(mriya::sync::SyncError::DeadlineExceeded {
        program: String::from("ssh"),
        stop_note: String::new(),
    });
    let syncer = Syncer::new(context.sync_config.clone(), runner.clone())
        .expect("the sync configuration should validate");
    let orchestrator = RunOrchestrator::new(context.backend.clone(), syncer);
    let mut manifest = RunManifest::new_at(
        "run-destination-deadline",
        ManifestMode::Run,
        RequestRecord::from_request(&context.request, |kind| kind.label().to_owned()),
        String::from("2026-01-01T00:00:00Z"),
    );
    let ledger = mriya::ResourceLedger::in_memory(mriya::AllocationScope::new(
        context.request.zone.clone(),
        context.request.project_id.clone(),
    ));
    let cancellation = mriya::Cancellation::never();
    let runtime = tokio::runtime::Runtime::new().expect("the async runtime should start");
    let result = {
        let mut recorder = RunRecorder::new(
            &mut manifest,
            vec![String::from("echo"), String::from("ok")],
        );
        runtime.block_on(orchestrator.execute_recorded(
            &RunInputs {
                request: &context.request,
                ledger: &ledger,
                source: (&context.source).into(),
                remote_command: "echo ok",
                cancellation: &cancellation,
                staged: true,
            },
            &mut recorder,
        ))
    };

    assert!(
        matches!(result, Err(RunError::Expired { .. })),
        "a deadline stop during path resolution must be an expiry: {result:?}"
    );
    assert_eq!(
        manifest.outcome.status,
        RunStatus::Expired,
        "the manifest must record an expired outcome"
    );
    assert_eq!(
        context.backend.events(),
        vec!["destroy"],
        "ownership-aware cleanup must remove the instance"
    );
    assert!(!mount_ran(&runner), "the mount must not run after a stop");
    assert!(!transfer_ran(&runner), "no transfer may run after a stop");
}
