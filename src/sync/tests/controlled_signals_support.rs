//! Harness for the real-signal child tests in [`super::controlled_signals`].
//!
//! The parent stages fixture scripts, spawns the helper test process as its own
//! process-group leader, and tears down both the helper group and the fixture
//! group when a wait times out. The fixture leader is resolved from its PID
//! file when published and from the helper's `/proc` children otherwise, so a
//! timeout before publication still stops the fixture.

#![cfg(target_os = "linux")]

use std::{
    os::unix::process::CommandExt as _,
    process::{Child, Command, Output, Stdio},
    time::{Duration, Instant},
};

use anyhow::Result;
use camino::{Utf8Path, Utf8PathBuf};

use super::{
    controlled_helpers::{child_pids, pid_is_stopped, read_pid, thread_count, wait_for_file},
    controlled_support::Sandbox,
};
use crate::sync::SyncConfig;

/// How long the parent waits for the fixture to mark itself ready.
pub(super) const READY_LIMIT: Duration = Duration::from_secs(10);
/// How long the parent waits for the helper to exit after a signal.
pub(super) const STOP_LIMIT: Duration = Duration::from_secs(15);

/// The fixture phase a real signal interrupts.
#[derive(Clone, Copy, Debug)]
pub(super) enum Phase {
    /// Workspace synchronization through `rsync`.
    Sync,
    /// The remote workload through `ssh`.
    Workload,
}

impl Phase {
    /// Returns the environment value that selects this phase in the helper.
    const fn as_str(self) -> &'static str {
        match self {
            Self::Sync => "sync",
            Self::Workload => "workload",
        }
    }
}

/// Name of the file the helper's spawn thread appends one PID to per process.
pub(super) const SPAWN_LOG_FILE: &str = "spawn-thread.pid";

/// Paths written by the fixture scripts inside one sandbox.
pub(super) struct FixturePaths {
    /// PID of the fixture script, which is its process-group leader.
    pub(super) leader_pid: Utf8PathBuf,
    /// PID of the descendant the fixture starts.
    pub(super) child_pid: Utf8PathBuf,
    /// Marker written once the descendant is running.
    pub(super) ready: Utf8PathBuf,
    /// Log the helper's spawn thread appends each spawned PID to, when the
    /// helper runs one.
    pub(super) spawn_log: Utf8PathBuf,
}

/// Builds a sync configuration pointing at the fixture scripts in `root`.
pub(super) fn fixture_config(root: &Utf8PathBuf) -> SyncConfig {
    SyncConfig {
        rsync_bin: root.join("rsync-fixture").into_string(),
        ssh_bin: root.join("ssh-fixture").into_string(),
        ssh_user: String::from("ubuntu"),
        remote_path: root.as_str().to_owned(),
        ssh_batch_mode: true,
        ssh_strict_host_key_checking: false,
        ssh_known_hosts_file: String::from("/dev/null"),
        ssh_identity_file: None,
        volume_mount_path: String::from("/mriya"),
        route_build_caches: false,
        create_cache_directories: false,
    }
}

/// Builds a fixture script that records its own PID, starts a descendant
/// holding the inherited pipe, marks readiness, and waits until killed.
///
/// The fixture's own shell is the process-group leader because the controlled
/// runner spawns it in a new group; recording that PID lets the parent kill
/// the whole fixture group on timeout.
pub(super) fn signal_holding_script(
    leader_pid: &Utf8Path,
    child_pid: &Utf8Path,
    ready: &Utf8Path,
) -> String {
    let leader = shell_escape::unix::escape(leader_pid.as_str().into());
    let child = shell_escape::unix::escape(child_pid.as_str().into());
    let escaped_ready = shell_escape::unix::escape(ready.as_str().into());
    format!(
        concat!(
            "#!/bin/sh\n",
            "printf %s $$ > {leader}\n",
            "sh -c 'printf %s $$ > \"$0\"; printf ready > \"$1\"; sleep 60' {child} {ready} &\n",
            "wait\n",
        ),
        leader = leader,
        child = child,
        ready = escaped_ready,
    )
}

/// Builds a fixture script that records its own PID, starts a descendant that
/// never marks readiness, and sleeps until killed.
///
/// The script records its PID before any work, so a readiness timeout still
/// finds the fixture's process-group leader even though `ready` is never
/// written.
pub(super) fn never_ready_script(leader_pid: &Utf8Path, child_pid: &Utf8Path) -> String {
    let leader = shell_escape::unix::escape(leader_pid.as_str().into());
    let child = shell_escape::unix::escape(child_pid.as_str().into());
    format!(
        concat!(
            "#!/bin/sh\n",
            "printf %s $$ > {leader}\n",
            "sh -c 'printf %s $$ > \"$0\"; sleep 60' {child} &\n",
            "wait\n",
        ),
        leader = leader,
        child = child,
    )
}

/// Writes the fixture scripts for `phase` into `sandbox`.
pub(super) fn write_fixtures(sandbox: &Sandbox, phase: Phase, active: &str) -> Result<()> {
    let idle = "#!/bin/sh\nexit 0\n";
    let (rsync_body, ssh_body) = match phase {
        Phase::Sync => (active, idle),
        Phase::Workload => (idle, active),
    };
    let _rsync = sandbox
        .write_script("rsync-fixture", rsync_body)
        .map_err(anyhow::Error::msg)?;
    let _ssh = sandbox
        .write_script("ssh-fixture", ssh_body)
        .map_err(anyhow::Error::msg)?;
    Ok(())
}

/// Returns the fixture paths inside `sandbox`.
pub(super) fn fixture_paths(sandbox: &Sandbox) -> FixturePaths {
    FixturePaths {
        leader_pid: sandbox.path("leader.pid"),
        child_pid: sandbox.path("child.pid"),
        ready: sandbox.path("ready"),
        spawn_log: sandbox.path(SPAWN_LOG_FILE),
    }
}

/// Builds the helper command for `phase` with optional extra environment.
fn helper_command(phase: Phase, sandbox: &Sandbox, extra_env: &[(&str, &str)]) -> Result<Command> {
    let executable = std::env::current_exe()?;
    let mut command = Command::new(executable);
    command
        .args([
            "--exact",
            "sync::tests::controlled_signals::real_signal_during_phase_helper_process",
            "--ignored",
            "--nocapture",
            "--test-threads=1",
        ])
        .env("MRIYA_TEST_SANDBOX_ROOT", sandbox.root().as_str())
        .env("MRIYA_TEST_SIGNAL_PHASE", phase.as_str())
        .process_group(0)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    for (key, value) in extra_env {
        command.env(key, value);
    }
    Ok(command)
}

/// Spawns the helper test process for `phase` in its own process group.
pub(super) fn spawn_helper(phase: Phase, sandbox: &Sandbox) -> Result<Child> {
    Ok(helper_command(phase, sandbox, &[])?.spawn()?)
}

/// Spawns the helper with a non-leader thread that keeps starting processes.
pub(super) fn spawn_helper_with_spawn_thread(phase: Phase, sandbox: &Sandbox) -> Result<Child> {
    Ok(helper_command(phase, sandbox, &[("MRIYA_TEST_SPAWN_THREAD", "1")])?.spawn()?)
}

/// Waits for `child` to reach a terminal state, or `false` once `limit` passes.
fn poll_exit(child: &mut Child, limit: Duration) -> Result<bool> {
    let started = Instant::now();
    while started.elapsed() < limit {
        if child.try_wait()?.is_some() {
            return Ok(true);
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    Ok(false)
}

/// Kills the process group led by `pid`, ignoring an already-gone group.
pub(super) fn kill_group(pid: u32) -> Result<()> {
    let raw = i32::try_from(pid)?;
    let group =
        rustix::process::Pid::from_raw(raw).ok_or_else(|| anyhow::anyhow!("invalid pid {pid}"))?;
    let _group_killed = rustix::process::kill_process_group(group, rustix::process::Signal::KILL);
    Ok(())
}

/// Sends `SIGSTOP` to the helper process.
///
/// # Errors
///
/// Returns an error when the helper PID cannot be converted to a signal
/// target.
fn signal_helper_stop(child: &Child) -> Result<()> {
    let raw = i32::try_from(child.id())?;
    let pid =
        rustix::process::Pid::from_raw(raw).ok_or_else(|| anyhow::anyhow!("invalid pid {raw}"))?;
    let _stopped = rustix::process::kill_process(pid, rustix::process::Signal::STOP);
    Ok(())
}

/// Waits until Linux reports every helper thread stopped.
///
/// # Errors
///
/// Returns an error when the `/proc` probe fails or the helper does not stop
/// within [`STOP_LIMIT`].
fn await_all_threads_stopped(child: &Child) -> Result<()> {
    let started = Instant::now();
    while !pid_is_stopped(child.id()).map_err(anyhow::Error::msg)? {
        if started.elapsed() >= STOP_LIMIT {
            anyhow::bail!("the helper did not stop within {STOP_LIMIT:?}");
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    Ok(())
}

/// Stops the helper process so it cannot spawn a fixture during discovery.
///
/// Sends `SIGSTOP` to the helper and waits until Linux reports every thread
/// under `/proc/<pid>/task` stopped, so the process-group discovery that
/// follows sees a frozen process tree. An already-exited helper is acceptable
/// here; the caller's kill and reap still run.
fn freeze_helper(child: &Child) -> Result<()> {
    signal_helper_stop(child)?;
    await_all_threads_stopped(child)
}

/// Finds the fixture process-group leaders started under the helper.
///
/// A readiness timeout can fire before the fixture writes `leader.pid`, so the
/// recorded PID is preferred when present and `/proc` children of the helper
/// are used otherwise. Each child the helper started is a fixture group
/// leader, belonging to a group distinct from the helper's own. A `/proc`
/// failure is reported, and the caller still terminates and reaps the helper
/// while marking fixture cleanup as unverified.
fn fixture_leaders(child: &Child, leader_pid_file: &Utf8Path) -> Result<Vec<u32>> {
    if let Ok(leader) = read_pid(leader_pid_file) {
        return Ok(vec![leader]);
    }
    child_pids(child.id()).map_err(anyhow::Error::msg)
}

/// Stops the helper, kills the helper's group and the fixture's groups, then
/// reaps the helper.
///
/// The helper is its own process-group leader, and the controlled runner puts
/// the fixture script in a separate process group, so both leaders are killed
/// explicitly before the helper is reaped. The helper is frozen first so it
/// cannot spawn a fixture between discovery and termination: once the helper
/// dies, its runner can no longer publish or clean up a fixture group, and the
/// fixture may be mid-startup when a readiness timeout fires. When discovery
/// fails, the helper is still terminated and reaped, and the returned error
/// reports fixture cleanup as unverified.
pub(super) fn terminate_helper(child: &mut Child, leader_pid_file: &Utf8Path) -> Result<()> {
    let frozen = freeze_helper(child);
    let fixtures = frozen.and_then(|()| fixture_leaders(child, leader_pid_file));
    finish_termination(child, fixtures)
}

/// Terminates and reaps a frozen helper around a discovery step.
///
/// `discover` runs after the helper is frozen and returns the fixture group
/// leaders to kill. The helper is killed and reaped regardless of discovery's
/// outcome; a discovery error still yields an error naming fixture cleanup as
/// unverified.
pub(super) fn finish_termination(child: &mut Child, fixtures: Result<Vec<u32>>) -> Result<()> {
    for leader in fixtures.as_deref().unwrap_or_default() {
        let _group_killed = kill_group(*leader);
    }
    let _helper_killed = kill_group(child.id());
    let _killed = child.kill();
    let _reaped = child.wait();
    fixtures.map(|_leaders| ()).map_err(|error| {
        anyhow::anyhow!("helper was terminated and reaped; fixture cleanup unverified: {error}")
    })
}

/// Reports whether the helper's threads all stopped and how many exist.
///
/// # Errors
///
/// Returns an error when the helper has fewer than two threads or is not
/// stopped, so a test can rely on multi-thread stop detection.
pub(super) fn assert_multithread_stopped(child: &Child) -> Result<()> {
    let threads = thread_count(child.id()).map_err(anyhow::Error::msg)?;
    if threads < 2 {
        anyhow::bail!("the helper has {threads} thread(s), expected at least two");
    }
    if !pid_is_stopped(child.id()).map_err(anyhow::Error::msg)? {
        anyhow::bail!("the helper's threads are not all stopped");
    }
    Ok(())
}

/// Splits discovery from termination so a test can observe the window.
///
/// Freezes the helper, discovers the fixture groups, and returns the
/// discovered leaders without killing anything. The caller must finish by
/// killing and reaping the helper.
pub(super) fn freeze_and_discover(child: &Child, leader_pid_file: &Utf8Path) -> Result<Vec<u32>> {
    freeze_helper(child)?;
    fixture_leaders(child, leader_pid_file)
}

/// Kills the helper and every fixture group in `leaders`, then reaps it.
pub(super) fn kill_and_reap(child: &mut Child, leaders: &[u32]) -> Result<()> {
    kill_group(child.id())?;
    for leader in leaders {
        kill_group(*leader)?;
    }
    let _killed = child.kill();
    let _reaped = child.wait();
    Ok(())
}

/// Waits for the fixture ready marker, tearing down the helper if it never
/// appears.
pub(super) fn require_ready(
    child: &mut Child,
    paths: &FixturePaths,
    limit: Duration,
) -> Result<()> {
    if wait_for_file(&paths.ready, limit) {
        return Ok(());
    }
    terminate_helper(child, &paths.leader_pid)?;
    anyhow::bail!("the fixture script never became ready");
}

/// Waits for `child` to exit, killing the helper and fixture groups and
/// reaping the helper if it outlives `limit`.
pub(super) fn wait_for_child(
    mut child: Child,
    limit: Duration,
    leader_pid_file: &Utf8Path,
) -> Result<Output> {
    if poll_exit(&mut child, limit)? {
        return Ok(child.wait_with_output()?);
    }
    terminate_helper(&mut child, leader_pid_file)?;
    anyhow::bail!("the helper process did not stop within {limit:?}");
}

/// Waits until the helper has a child process and returns its PID.
pub(super) fn wait_for_child_of(parent: u32, limit: Duration) -> Result<u32> {
    let started = Instant::now();
    while started.elapsed() < limit {
        if let Some(pid) = child_pids(parent)
            .map_err(anyhow::Error::msg)?
            .into_iter()
            .min()
        {
            return Ok(pid);
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    anyhow::bail!("the helper started no fixture child within {limit:?}")
}
