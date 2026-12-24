//! Behavioural tests for the benchmark observation seam.
//!
//! Support (the scripted backend and runner) lives in `support.rs`; these
//! tests assert the phases the orchestrator reports and that an observer
//! cannot change a run's result.

#[path = "bench_observer/support.rs"]
mod support;

#[path = "bench_observer/teardown.rs"]
mod teardown;

use mriya::{RunOrchestrator, Syncer, bench::record::PhaseKind};
use support::*;

#[test]
fn a_complete_run_reports_every_phase_in_order() {
    let fixture = fixture().expect("a fixture");
    // The authenticated readiness probe, rsync, and the remote command each
    // consume a scripted status. The probe belongs to the Bootstrap phase, so
    // it must not add a phase of its own.
    let (result, observer) = run_once(&fixture, ScriptedBackend::default(), [0, 0, 0], None)
        .expect("the run fixture should build");
    result.expect("the run should succeed");

    assert_eq!(
        observer.phases(),
        vec![
            PhaseKind::Allocate,
            PhaseKind::Bootstrap,
            PhaseKind::Sync,
            PhaseKind::RemoteExecution,
            PhaseKind::Teardown,
        ],
        "each phase is reported exactly once, in execution order"
    );
}

#[test]
fn a_mounted_cache_is_reported_as_the_cache_restore_phase() {
    let fixture = fixture().expect("a fixture");
    // The readiness probe, mount, cache directories, guest alias check, rsync,
    // the remote command, and unmount each consume a status.
    let (result, observer) = run_once(
        &fixture,
        ScriptedBackend::default(),
        [0, 0, 0, 0, 0, 0, 0],
        Some("11111111-2222-3333-4444-555555555555"),
    )
    .expect("the run fixture should build");
    result.expect("the run should succeed");

    assert!(
        observer.phases().contains(&PhaseKind::CacheRestore),
        "a mounted volume is its own phase: {:?}",
        observer.phases()
    );
}

#[test]
fn a_failed_teardown_is_reported_as_a_failed_phase() {
    let fixture = fixture().expect("a fixture");
    let (result, observer) = run_once(
        &fixture,
        ScriptedBackend {
            fail_teardown: true,
        },
        [0, 0, 0],
        None,
    )
    .expect("the run fixture should build");
    assert!(result.is_err(), "the teardown failure must surface");

    let finished = finished_phases(&observer);
    assert!(
        finished.contains(&(PhaseKind::Teardown, false)),
        "a failed teardown is reported as failed, not omitted: {finished:?}"
    );
}

#[test]
fn the_default_observer_changes_nothing_about_the_result() {
    let fixture = fixture().expect("a fixture");
    // The readiness probe, the rsync call, and the remote command each consume
    // a scripted status.
    let syncer =
        Syncer::new(fixture.config.clone(), ScriptedRunner::new([0, 0, 0])).expect("a syncer");
    let orchestrator = RunOrchestrator::new(ScriptedBackend::default(), syncer);

    let runtime = tokio::runtime::Runtime::new().expect("a runtime");
    let request = request(None).expect("a valid instance request");
    let result = runtime
        .block_on(async {
            orchestrator
                .execute(&request, &fixture.source, "cargo test")
                .await
        })
        .expect("the run should succeed");
    assert_eq!(result.exit_code, Some(0));
}

#[test]
fn a_hook_that_exits_non_zero_fails_the_run() {
    let fixture = fixture().expect("a fixture");
    // The readiness probe succeeds, rsync succeeds, the pre-workload hook exits
    // 1, and the workload would succeed if it ran.
    let syncer =
        Syncer::new(fixture.config.clone(), ScriptedRunner::new([0, 0, 1, 0])).expect("a syncer");
    let orchestrator =
        RunOrchestrator::new(ScriptedBackend::default(), syncer).with_pre_workload_command("probe");

    let runtime = tokio::runtime::Runtime::new().expect("a runtime");
    let request = request(None).expect("a valid instance request");
    let result = runtime.block_on(async {
        orchestrator
            .execute(&request, &fixture.source, "cargo test")
            .await
    });
    assert!(
        result.is_err(),
        "a hook that exits non-zero must not be treated as a measurement"
    );
}
