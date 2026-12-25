//! Regression tests for recorded-run destination safety.
//!
//! A staged run sends the tree with `--delete`. If its destination equals or
//! nests inside the cache mount, or reaches the mount through a remote
//! symlink, the exact transfer would delete retained cache files. Each case
//! asserts the run is refused before the mount and the transfer start.

use mriya::{RunError, RunInputs, RunOrchestrator, sync::Syncer, test_support::ScriptedRunner};

use super::{test_doubles::ScriptedBackend, test_helpers::build_run_context};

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
    let runtime = tokio::runtime::Runtime::new().expect("the async runtime should start");
    runtime.block_on(orchestrator.execute_inputs(&RunInputs {
        request,
        source,
        remote_command: "echo ok",
        staged: true,
    }))
}

/// Asserts the run was refused before mounting and before any transfer.
fn assert_refused_before_mount_and_transfer(
    runner: &ScriptedRunner,
    backend: &ScriptedBackend,
    expected_destroys: u32,
    result: &Result<
        mriya::RemoteCommandOutput,
        RunError<super::test_doubles::ScriptedBackendError>,
    >,
) {
    assert!(
        matches!(result, Err(RunError::InvalidDestination { .. })),
        "an unsafe destination must be refused, got {result:?}"
    );
    let invocations = runner.invocations();
    let mounted = invocations.iter().any(|invocation| {
        invocation
            .args
            .iter()
            .any(|arg| arg.to_string_lossy().contains("mount /dev/vdb"))
    });
    assert!(!mounted, "the cache mount must not run: {invocations:?}");
    let transferred = invocations
        .iter()
        .any(|invocation| invocation.program == "rsync");
    assert!(!transferred, "no transfer may run: {invocations:?}");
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

    assert_refused_before_mount_and_transfer(&runner, &backend, 0, &result);
}

#[test]
fn a_destination_nested_in_the_mount_is_refused_before_the_mount() {
    let (orchestrator, runner, backend, request, source, _source_tmp) =
        orchestrator("/mriya/baseline", "/mriya");

    let result = run_staged(&orchestrator, &request, &source);

    assert_refused_before_mount_and_transfer(&runner, &backend, 0, &result);
}

#[test]
fn a_parent_component_reaching_the_mount_is_refused_before_the_mount() {
    let (orchestrator, runner, backend, request, source, _source_tmp) =
        orchestrator("/tmp/../mriya/baseline", "/mriya");

    let result = run_staged(&orchestrator, &request, &source);

    assert_refused_before_mount_and_transfer(&runner, &backend, 0, &result);
}

#[test]
fn a_symlink_resolved_destination_in_the_mount_is_refused_before_the_mount() {
    let (orchestrator, runner, backend, request, source, _source_tmp) =
        orchestrator("/work", "/mriya");
    // The guest resolves `/work` through a symlink to `/mriya/baseline`.
    runner.push_output(Some(0), "/mriya/baseline\0/mriya\0", "");

    let result = run_staged(&orchestrator, &request, &source);

    assert_refused_before_mount_and_transfer(&runner, &backend, 1, &result);
}

#[test]
fn an_unresolvable_destination_is_refused_before_the_mount() {
    let (orchestrator, runner, backend, request, source, _source_tmp) =
        orchestrator("/work", "/mriya");
    runner.push_output(Some(1), "", "realpath: cannot resolve\n");

    let result = run_staged(&orchestrator, &request, &source);

    assert_refused_before_mount_and_transfer(&runner, &backend, 1, &result);
}

#[test]
fn a_disjoint_destination_proceeds_to_mount_and_transfer() {
    let (orchestrator, runner, backend, request, source, _source_tmp) =
        orchestrator("/work", "/mriya");
    // resolved realpath for `/work` and `/mriya`, then mount, rsync, workload.
    runner.push_output(Some(0), "/work\0/mriya\0", "");
    runner.push_success();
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
