//! Real-signal child tests for controlled sync and workload execution.
//!
//! These tests deliver a real `SIGINT` to a helper test process whose signal
//! supervisor records the stop while a fixture `rsync` or `ssh` script holds
//! an active descendant. The helper asserts the controlled call returns a
//! cancellation and the descendant leaves the Linux process table, so the
//! signal-to-cleanup path is exercised through real OS signal delivery rather
//! than an injected stop request.
//!
//! The helper is spawned as its own process-group leader, while each fixture
//! script runs in the process group the controlled runner gives it. The parent
//! records both group leaders so a timeout can kill the helper and every
//! fixture process and then reap the helper.

#![cfg(target_os = "linux")]

use std::{
    os::unix::process::CommandExt as _,
    process::{Child, Command, Output, Stdio},
    time::{Duration, Instant},
};

use anyhow::{Result, ensure};
use camino::{Utf8Path, Utf8PathBuf};
use rstest::rstest;

use super::{
    controlled_helpers::{read_pid, wait_for_file, wait_for_pid_gone},
    controlled_support::Sandbox,
};
use crate::{
    backend::InstanceNetworking,
    run_control::{RunControl, StopReason},
    run_signal::spawn_signal_supervisor,
    sync::{ControlledCall, ProcessCommandRunner, SyncConfig, SyncError, Syncer},
};

/// How long the parent waits for the fixture to mark itself ready.
const READY_LIMIT: Duration = Duration::from_secs(10);
/// How long the parent waits for the helper to exit after a signal.
const STOP_LIMIT: Duration = Duration::from_secs(15);

/// The fixture phase a real signal interrupts.
#[derive(Clone, Copy, Debug)]
enum Phase {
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

/// Paths written by the fixture scripts inside one sandbox.
struct FixturePaths {
    /// PID of the fixture script, which is its process-group leader.
    leader_pid: Utf8PathBuf,
    /// PID of the descendant the fixture starts.
    child_pid: Utf8PathBuf,
    /// Marker written once the descendant is running.
    ready: Utf8PathBuf,
}

/// Builds a sync configuration pointing at the fixture scripts in `root`.
fn fixture_config(root: &Utf8PathBuf) -> SyncConfig {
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
fn signal_holding_script(leader_pid: &Utf8Path, child_pid: &Utf8Path, ready: &Utf8Path) -> String {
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
fn never_ready_script(leader_pid: &Utf8Path, child_pid: &Utf8Path) -> String {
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
fn write_fixtures(sandbox: &Sandbox, phase: Phase, active: &str) -> Result<()> {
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
fn fixture_paths(sandbox: &Sandbox) -> FixturePaths {
    FixturePaths {
        leader_pid: sandbox.path("leader.pid"),
        child_pid: sandbox.path("child.pid"),
        ready: sandbox.path("ready"),
    }
}

/// Spawns the helper test process for `phase` in its own process group.
fn spawn_helper(phase: Phase, sandbox: &Sandbox) -> Result<Child> {
    let executable = std::env::current_exe()?;
    Ok(Command::new(executable)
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
        .stderr(Stdio::piped())
        .spawn()?)
}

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
fn kill_group(pid: u32) -> Result<()> {
    let raw = i32::try_from(pid)?;
    let group =
        rustix::process::Pid::from_raw(raw).ok_or_else(|| anyhow::anyhow!("invalid pid {pid}"))?;
    let _group_killed = rustix::process::kill_process_group(group, rustix::process::Signal::KILL);
    Ok(())
}

/// Kills the helper's group and the fixture's group, then reaps the helper.
///
/// The helper is its own process-group leader, and the controlled runner puts
/// the fixture script in a separate process group, so both leaders are killed
/// explicitly before the helper is reaped. The fixture PID is read before the
/// helper is signalled: once the helper dies, its runner can no longer publish
/// or clean up the fixture group, and the fixture may be mid-startup when a
/// readiness timeout fires.
fn terminate_helper(child: &mut Child, leader_pid_file: &Utf8Path) -> Result<()> {
    let fixture = read_pid(leader_pid_file).ok();
    kill_group(child.id())?;
    if let Some(leader) = fixture {
        kill_group(leader)?;
    }
    let _killed = child.kill();
    let _reaped = child.wait();
    Ok(())
}

/// Waits for the fixture ready marker, tearing down the helper if it never
/// appears.
fn require_ready(child: &mut Child, paths: &FixturePaths, limit: Duration) -> Result<()> {
    if wait_for_file(&paths.ready, limit) {
        return Ok(());
    }
    terminate_helper(child, &paths.leader_pid)?;
    anyhow::bail!("the fixture script never became ready");
}

/// Waits for `child` to exit, killing the helper and fixture groups and
/// reaping the helper if it outlives `limit`.
fn wait_for_child(mut child: Child, limit: Duration, leader_pid_file: &Utf8Path) -> Result<Output> {
    if poll_exit(&mut child, limit)? {
        return Ok(child.wait_with_output()?);
    }
    terminate_helper(&mut child, leader_pid_file)?;
    anyhow::bail!("the helper process did not stop within {limit:?}");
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
