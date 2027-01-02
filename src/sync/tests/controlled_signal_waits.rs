//! Held-termination tests for the real-signal child helper harness.
//!
//! These tests freeze a helper without killing it and observe the window
//! between freezing and termination: the freeze must wait for every helper
//! thread, a frozen helper must start no new fixture, discovery failures must
//! still terminate and reap the helper, and a descendant started after
//! discovery must die with its process group. Each test holds a
//! [`TerminationGuard`] so an early return still tears down both process
//! groups.

#![cfg(target_os = "linux")]

use std::time::Duration;

use anyhow::{Result, ensure};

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
        FixturePaths,
        Phase,
        READY_LIMIT,
        assert_multithread_stopped,
        finish_termination,
        fixture_paths,
        freeze_and_discover,
        kill_group,
        signal_holding_script,
        spawn_helper,
        spawn_helper_with_spawn_thread,
        wait_for_child_of,
        write_fixtures,
    },
    controlled_support::Sandbox,
};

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

/// An early return before the fixture records its PID still tears it down.
///
/// The guard is the only cleanup path if a wait fails before `leader.pid`
/// exists. Returning from the test at that point runs the guard's drop, which
/// freezes every helper thread, finds the unpublished fixture through the
/// helper's `/proc` children, and kills the helper and fixture groups.
#[test]
fn an_early_return_before_pid_publication_tears_down_the_fixture() -> Result<()> {
    let sandbox = Sandbox::open().map_err(anyhow::Error::msg)?;
    let paths = fixture_paths(&sandbox);
    let slow = format!(
        "#!/bin/sh\nsleep 30\nprintf %s $$ > {}\nsleep 30\n",
        paths.leader_pid.as_str()
    );
    write_fixtures(&sandbox, Phase::Sync, &slow)?;
    let (helper_pid, fixture) = early_return_before_publication(&sandbox, &paths)?;
    wait_for_pid_gone(helper_pid).map_err(anyhow::Error::msg)?;
    wait_for_pid_gone(fixture).map_err(anyhow::Error::msg)?;
    Ok(())
}

/// Starts a helper with an unpublished fixture and returns before cleanup.
fn early_return_before_publication(sandbox: &Sandbox, paths: &FixturePaths) -> Result<(u32, u32)> {
    let guard = TerminationGuard::new(spawn_helper(Phase::Sync, sandbox)?);
    let helper_pid = guard.child().id();
    let fixture = wait_for_child_of(helper_pid, READY_LIMIT)?;
    ensure!(
        !path_exists(&paths.leader_pid),
        "the fixture must not publish its PID before the early return"
    );
    // `guard` is not disarmed, so its drop finds the unpublished fixture.
    Ok((helper_pid, fixture))
}
