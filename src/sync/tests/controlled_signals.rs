//! Real-signal child tests for controlled sync and workload execution.
//!
//! These tests deliver a real `SIGINT` to a helper test process whose signal
//! supervisor records the stop while a fixture `rsync` or `ssh` script holds
//! an active descendant. The helper asserts the controlled call returns a
//! cancellation and the descendant leaves the Linux process table, so the
//! signal-to-cleanup path is exercised through real OS signal delivery rather
//! than an injected stop request.
//!
//! The harness in [`super::controlled_signals_support`] spawns the helper as
//! its own process-group leader and kills both the helper group and the
//! fixture group on timeout.

#![cfg(target_os = "linux")]

use std::time::Duration;

use anyhow::{Result, ensure};
use camino::Utf8PathBuf;
use rstest::rstest;

use super::{
    controlled_helpers::{
        child_pids,
        count_lines,
        path_exists,
        pid_is_stopped,
        read_pid,
        thread_count,
        wait_for_file,
        wait_for_lines,
        wait_for_pid_gone,
    },
    controlled_signal_guard::TerminationGuard,
    controlled_signals_support::{
        Phase,
        READY_LIMIT,
        STOP_LIMIT,
        assert_multithread_stopped,
        finish_termination,
        fixture_config,
        fixture_paths,
        freeze_and_discover,
        kill_group,
        never_ready_script,
        require_ready,
        signal_holding_script,
        spawn_helper,
        spawn_helper_with_spawn_thread,
        wait_for_child,
        wait_for_child_of,
        write_fixtures,
    },
    controlled_support::Sandbox,
};
use crate::{
    backend::InstanceNetworking,
    run_control::{RunControl, StopReason},
    run_signal::spawn_signal_supervisor,
    sync::{ControlledCall, ProcessCommandRunner, SyncError, Syncer},
};

/// Helper process: registers the real supervisor, runs one controlled phase
/// against the fixture scripts, and reports whether the signal stopped it.
#[test]
#[ignore = "helper process; spawned by the real-signal phase tests"]
fn real_signal_during_phase_helper_process() {
    let source =
        std::env::var("MRIYA_TEST_SANDBOX_ROOT").expect("sandbox root is set by the parent");
    let mode = std::env::var("MRIYA_TEST_SIGNAL_PHASE").expect("phase is set by the parent");
    let root = Utf8PathBuf::from(source);
    let config = fixture_config(&root);
    if std::env::var("MRIYA_TEST_SPAWN_THREAD").is_ok() {
        super::controlled_spawn_thread::start(&root);
    }
    let syncer = Syncer::new(config, ProcessCommandRunner).expect("the syncer builds");
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .expect("the helper runtime builds");
    let control = RunControl::new();
    let supervisor = runtime
        .block_on(async { spawn_signal_supervisor(control.clone(), |_| {}) })
        .expect("signal handlers register");
    let network = InstanceNetworking {
        public_ip: std::net::IpAddr::V4(std::net::Ipv4Addr::LOCALHOST),
        ssh_port: 2222,
    };
    let result = match mode.as_str() {
        "sync" => syncer.sync_controlled(
            root.as_path(),
            &syncer.config().remote_destination(&network),
            &ControlledCall::new(&control, &mockable::DefaultEnv),
        ),
        "workload" => syncer
            .run_remote_controlled(
                &network,
                "echo hello",
                &ControlledCall::new(&control, &mockable::DefaultEnv),
            )
            .map(|_| ()),
        other => panic!("unknown phase {other:?}"),
    };
    supervisor.stop();
    match result {
        Err(SyncError::Cancelled { reason, .. }) => {
            assert_eq!(
                reason,
                StopReason::Interrupted,
                "the SIGINT must stop the phase"
            );
        }
        other => panic!("expected a cancellation, got {other:?}"),
    }
    let pid_file = root.join("child.pid");
    let descendant = read_pid(&pid_file).expect("the fixture records its descendant PID");
    wait_for_pid_gone(descendant).expect("the descendant must be gone when the phase returns");
}

/// A real `SIGINT` delivered to the supervisor stops the active fixture
/// process group and leaves no descendant behind.
#[rstest]
#[case::sync(Phase::Sync)]
#[case::workload(Phase::Workload)]
fn a_real_signal_stops_the_phase_and_its_descendants(#[case] phase: Phase) -> Result<()> {
    let sandbox = Sandbox::open().map_err(anyhow::Error::msg)?;
    let paths = fixture_paths(&sandbox);
    let holding = signal_holding_script(&paths.leader_pid, &paths.child_pid, &paths.ready);
    write_fixtures(&sandbox, phase, &holding)?;
    let mut child = spawn_helper(phase, &sandbox)?;
    require_ready(&mut child, &paths, READY_LIMIT)?;
    let pid = i32::try_from(child.id())?;
    rustix::process::kill_process(
        rustix::process::Pid::from_raw(pid).ok_or_else(|| anyhow::anyhow!("invalid helper pid"))?,
        rustix::process::Signal::INT,
    )?;
    let output = wait_for_child(child, STOP_LIMIT, &paths.leader_pid)?;
    ensure!(
        output.status.success(),
        "the helper must observe a clean cancellation: status {:?}; stdout: {}; stderr: {}",
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let descendant = read_pid(&paths.child_pid).map_err(anyhow::Error::msg)?;
    wait_for_pid_gone(descendant).map_err(anyhow::Error::msg)?;
    Ok(())
}

/// A parent timeout kills and reaps the helper and stops the fixture group.
#[test]
fn a_timed_out_helper_is_reaped_and_its_fixture_is_gone() -> Result<()> {
    let sandbox = Sandbox::open().map_err(anyhow::Error::msg)?;
    let paths = fixture_paths(&sandbox);
    let holding = signal_holding_script(&paths.leader_pid, &paths.child_pid, &paths.ready);
    write_fixtures(&sandbox, Phase::Sync, &holding)?;
    let helper = spawn_helper(Phase::Sync, &sandbox)?;
    let helper_pid = helper.id();
    ensure!(
        wait_for_file(&paths.ready, READY_LIMIT),
        "the fixture must become ready before the forced timeout"
    );
    let fixture_pid = read_pid(&paths.leader_pid).map_err(anyhow::Error::msg)?;
    let descendant = read_pid(&paths.child_pid).map_err(anyhow::Error::msg)?;
    let error = wait_for_child(helper, Duration::from_millis(200), &paths.leader_pid)
        .err()
        .ok_or_else(|| anyhow::anyhow!("the helper must time out"))?;
    ensure!(error.to_string().contains("did not stop"), "{error}");
    wait_for_pid_gone(helper_pid).map_err(anyhow::Error::msg)?;
    wait_for_pid_gone(fixture_pid).map_err(anyhow::Error::msg)?;
    wait_for_pid_gone(descendant).map_err(anyhow::Error::msg)?;
    Ok(())
}

/// A readiness timeout kills and reaps the helper and stops the fixture group.
#[test]
fn a_helper_that_never_becomes_ready_is_reaped_with_its_fixture() -> Result<()> {
    let sandbox = Sandbox::open().map_err(anyhow::Error::msg)?;
    let paths = fixture_paths(&sandbox);
    let stuck = never_ready_script(&paths.leader_pid, &paths.child_pid);
    write_fixtures(&sandbox, Phase::Sync, &stuck)?;
    let mut helper = spawn_helper(Phase::Sync, &sandbox)?;
    let helper_pid = helper.id();
    ensure!(
        wait_for_file(&paths.child_pid, READY_LIMIT),
        "the fixture must start its descendant before the readiness timeout"
    );
    let fixture_pid = read_pid(&paths.leader_pid).map_err(anyhow::Error::msg)?;
    let descendant = read_pid(&paths.child_pid).map_err(anyhow::Error::msg)?;
    let error = require_ready(&mut helper, &paths, Duration::from_millis(50))
        .err()
        .ok_or_else(|| anyhow::anyhow!("the helper must time out waiting for readiness"))?;
    ensure!(error.to_string().contains("never became ready"), "{error}");
    wait_for_pid_gone(helper_pid).map_err(anyhow::Error::msg)?;
    wait_for_pid_gone(fixture_pid).map_err(anyhow::Error::msg)?;
    wait_for_pid_gone(descendant).map_err(anyhow::Error::msg)?;
    Ok(())
}

/// Freezing waits until every helper thread is stopped.
///
/// The helper runs a multi-threaded runtime, so stopping only the group leader
/// would leave another thread able to start a fixture after discovery. The
/// freeze waits for every `/proc/<pid>/task` entry to report a stopped state.
/// A guard tears the helper and fixture down if the assertions fail.
#[test]
fn freezing_the_helper_waits_for_every_thread_to_stop() -> Result<()> {
    let sandbox = Sandbox::open().map_err(anyhow::Error::msg)?;
    let paths = fixture_paths(&sandbox);
    let holding = signal_holding_script(&paths.leader_pid, &paths.child_pid, &paths.ready);
    write_fixtures(&sandbox, Phase::Sync, &holding)?;
    let mut guard = TerminationGuard::new(spawn_helper(Phase::Sync, &sandbox)?);
    ensure!(
        wait_for_file(&paths.ready, READY_LIMIT),
        "the helper must be running before the freeze"
    );
    let fixture = read_pid(&paths.leader_pid).map_err(anyhow::Error::msg)?;
    guard.record_fixture(fixture);
    let leaders = freeze_and_discover(guard.child(), &paths.leader_pid)?;
    guard.record_discovered(&leaders);
    assert_multithread_stopped(guard.child())?;
    let helper_pid = guard.child().id();
    guard.kill_and_reap();
    wait_for_pid_gone(helper_pid).map_err(anyhow::Error::msg)?;
    wait_for_pid_gone(fixture).map_err(anyhow::Error::msg)?;
    Ok(())
}

/// A non-leader helper thread cannot start a process once the helper is
/// frozen.
///
/// The helper runs a thread that repeatedly launches sleepers. Waiting for
/// only the thread-group leader to stop would leave that thread running
/// through discovery. The freeze waits for every `/proc/<pid>/task` entry to
/// report stopped, so the spawn log and the helper's child set stay unchanged
/// for several spawn intervals after the freeze completes.
#[test]
fn a_frozen_helper_starts_no_fixture_from_a_non_leader_thread() -> Result<()> {
    let sandbox = Sandbox::open().map_err(anyhow::Error::msg)?;
    let paths = fixture_paths(&sandbox);
    let holding = signal_holding_script(&paths.leader_pid, &paths.child_pid, &paths.ready);
    write_fixtures(&sandbox, Phase::Sync, &holding)?;
    let mut guard = TerminationGuard::new(spawn_helper_with_spawn_thread(Phase::Sync, &sandbox)?);
    ensure!(
        wait_for_file(&paths.ready, READY_LIMIT),
        "the fixture must become ready before the freeze"
    );
    ensure!(
        wait_for_lines(&paths.spawn_log, 2, READY_LIMIT).map_err(anyhow::Error::msg)?,
        "the spawn thread must have launched sleepers before the freeze"
    );
    let fixture = read_pid(&paths.leader_pid).map_err(anyhow::Error::msg)?;
    guard.record_fixture(fixture);
    let leaders = freeze_and_discover(guard.child(), &paths.leader_pid)?;
    guard.record_discovered(&leaders);
    assert_multithread_stopped(guard.child())?;
    let lines_at_freeze = count_lines(&paths.spawn_log).map_err(anyhow::Error::msg)?;
    let mut children_at_freeze = child_pids(guard.child().id()).map_err(anyhow::Error::msg)?;
    children_at_freeze.sort_unstable();
    std::thread::sleep(Duration::from_millis(250));
    ensure!(
        count_lines(&paths.spawn_log).map_err(anyhow::Error::msg)? == lines_at_freeze,
        "the frozen helper's spawn thread must not launch a sleeper"
    );
    let mut children_after = child_pids(guard.child().id()).map_err(anyhow::Error::msg)?;
    children_after.sort_unstable();
    ensure!(
        children_after == children_at_freeze,
        "the frozen helper's child set changed: {children_at_freeze:?} -> {children_after:?}, \
         threads={}, stopped={}",
        thread_count(guard.child().id()).map_err(anyhow::Error::msg)?,
        pid_is_stopped(guard.child().id()).map_err(anyhow::Error::msg)?,
    );
    let helper_pid = guard.child().id();
    guard.kill_and_reap();
    wait_for_pid_gone(helper_pid).map_err(anyhow::Error::msg)?;
    Ok(())
}

/// A discovery failure still terminates and reaps the helper and its fixture.
///
/// The returned error reports fixture cleanup as unverified, so the test kills
/// the recorded fixture group itself and verifies its exit before asserting on
/// the error. A guard also cleans up if any wait before that point fails.
#[test]
fn a_discovery_failure_still_reaps_the_helper() -> Result<()> {
    let sandbox = Sandbox::open().map_err(anyhow::Error::msg)?;
    let paths = fixture_paths(&sandbox);
    let holding = signal_holding_script(&paths.leader_pid, &paths.child_pid, &paths.ready);
    write_fixtures(&sandbox, Phase::Sync, &holding)?;
    let mut guard = TerminationGuard::new(spawn_helper(Phase::Sync, &sandbox)?);
    let helper_pid = guard.child().id();
    ensure!(
        wait_for_file(&paths.ready, READY_LIMIT),
        "the helper must be running before the freeze"
    );
    let fixture_pid = read_pid(&paths.leader_pid).map_err(anyhow::Error::msg)?;
    guard.record_fixture(fixture_pid);
    let descendant = read_pid(&paths.child_pid).map_err(anyhow::Error::msg)?;
    let failure = finish_termination(
        guard.child_mut(),
        Err(anyhow::anyhow!("simulated scan failure")),
    )
    .err();
    let _fixture_killed = kill_group(fixture_pid);
    let fixture_gone = wait_for_pid_gone(fixture_pid);
    let descendant_gone = wait_for_pid_gone(descendant);
    let helper_gone = wait_for_pid_gone(helper_pid);
    fixture_gone.map_err(anyhow::Error::msg)?;
    descendant_gone.map_err(anyhow::Error::msg)?;
    helper_gone.map_err(anyhow::Error::msg)?;
    guard.disarm();
    let error =
        failure.ok_or_else(|| anyhow::anyhow!("a discovery failure must return an error"))?;
    ensure!(
        error.to_string().contains("fixture cleanup unverified"),
        "the error must mark fixture cleanup unverified: {error}"
    );
    Ok(())
}

/// A fixture descendant started after discovery is still killed with its
/// process group.
///
/// The helper is frozen before discovery so it cannot start a new fixture
/// while the parent scans. The fixture leader itself stays runnable, delays
/// its descendant until after discovery, and that descendant inherits the
/// leader's process group, so killing the group after discovery stops it too.
#[test]
fn a_descendant_started_after_discovery_is_killed_with_its_group() -> Result<()> {
    let sandbox = Sandbox::open().map_err(anyhow::Error::msg)?;
    let paths = fixture_paths(&sandbox);
    let slow = format!(
        "#!/bin/sh\nprintf %s $$ > {}\nsleep 1\nsh -c 'printf %s $$ > {}; sleep 60' &\nwait\n",
        paths.leader_pid.as_str(),
        paths.child_pid.as_str()
    );
    write_fixtures(&sandbox, Phase::Sync, &slow)?;
    let mut guard = TerminationGuard::new(spawn_helper(Phase::Sync, &sandbox)?);
    let helper_pid = guard.child().id();
    let fixture = wait_for_child_of(helper_pid, READY_LIMIT)?;
    guard.record_fixture(fixture);
    let leaders = freeze_and_discover(guard.child(), &paths.leader_pid)?;
    guard.record_discovered(&leaders);
    ensure!(
        leaders.contains(&fixture),
        "discovery must find the frozen helper's fixture: {leaders:?}"
    );
    ensure!(
        !path_exists(&paths.child_pid),
        "the descendant must start after discovery to exercise the window"
    );
    ensure!(
        wait_for_file(&paths.child_pid, READY_LIMIT),
        "the fixture must start its descendant after discovery"
    );
    let descendant = read_pid(&paths.child_pid).map_err(anyhow::Error::msg)?;
    guard.kill_and_reap();
    wait_for_pid_gone(helper_pid).map_err(anyhow::Error::msg)?;
    wait_for_pid_gone(fixture).map_err(anyhow::Error::msg)?;
    wait_for_pid_gone(descendant).map_err(anyhow::Error::msg)?;
    Ok(())
}

/// A readiness timeout before the fixture publishes its PID still stops it.
///
/// The fixture sleeps before writing `leader.pid`, so the recorded-PID path
/// cannot find it. The parent discovers the fixture group from the helper's
/// children in `/proc` and kills it, so no fixture process survives.
#[test]
fn a_readiness_timeout_before_pid_publication_still_stops_the_fixture() -> Result<()> {
    let sandbox = Sandbox::open().map_err(anyhow::Error::msg)?;
    let paths = fixture_paths(&sandbox);
    let slow = format!(
        "#!/bin/sh\nsleep 30\nprintf %s $$ > {}\nsleep 30\n",
        paths.leader_pid.as_str()
    );
    write_fixtures(&sandbox, Phase::Sync, &slow)?;
    let mut helper = spawn_helper(Phase::Sync, &sandbox)?;
    let helper_pid = helper.id();
    let fixture = wait_for_child_of(helper_pid, READY_LIMIT)?;
    ensure!(
        !path_exists(&paths.leader_pid),
        "the fixture must not have published its PID yet"
    );
    let error = require_ready(&mut helper, &paths, Duration::from_millis(50))
        .err()
        .ok_or_else(|| anyhow::anyhow!("the helper must time out waiting for readiness"))?;
    ensure!(error.to_string().contains("never became ready"), "{error}");
    wait_for_pid_gone(helper_pid).map_err(anyhow::Error::msg)?;
    wait_for_pid_gone(fixture).map_err(anyhow::Error::msg)?;
    Ok(())
}
