//! Real-signal child tests for controlled sync and workload execution.
//!
//! These tests deliver a real `SIGINT` to a helper test process whose signal
//! supervisor records the stop while a fixture `rsync` or `ssh` script holds
//! an active descendant. The helper asserts the controlled call returns a
//! cancellation and the descendant leaves the Linux process table, so the
//! signal-to-cleanup path is exercised through real OS signal delivery rather
//! than an injected stop request.

#![cfg(target_os = "linux")]

use std::{
    process::{Command, Output, Stdio},
    time::{Duration, Instant},
};

use anyhow::{Result, ensure};
use camino::Utf8PathBuf;
use rstest::rstest;

use super::{
    controlled_helpers::{read_pid, wait_for_file, wait_for_pid_gone},
    controlled_support::{Sandbox, holding_script},
};
use crate::{
    backend::InstanceNetworking,
    run_control::{RunControl, StopReason},
    run_signal::spawn_signal_supervisor,
    sync::{ControlledCall, ProcessCommandRunner, SyncConfig, SyncError, Syncer},
};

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

/// Waits for `child` to reach a terminal state, or `None` once `limit` passes.
fn poll_exit(child: &mut std::process::Child, limit: Duration) -> Result<bool> {
    let started = Instant::now();
    while started.elapsed() < limit {
        if child.try_wait()?.is_some() {
            return Ok(true);
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    Ok(false)
}

/// Kills the helper process group and reaps the helper.
///
/// The helper runs its own signal supervisor and fixture descendants, all in
/// its process group. Killing the group before reaping leaves nothing running
/// when a test times out.
fn kill_helper_group(child: &mut std::process::Child) -> Result<()> {
    let pid = i32::try_from(child.id())?;
    let process_group =
        rustix::process::Pid::from_raw(pid).ok_or_else(|| anyhow::anyhow!("invalid helper pid"))?;
    let _group_killed =
        rustix::process::kill_process_group(process_group, rustix::process::Signal::KILL);
    let _killed = child.kill();
    let _reaped = child.wait();
    Ok(())
}

/// Waits for `child` to exit, killing the helper group and reaping it if it
/// outlives `limit`.
fn wait_for_child(mut child: std::process::Child, limit: Duration) -> Result<Output> {
    if poll_exit(&mut child, limit)? {
        return Ok(child.wait_with_output()?);
    }
    kill_helper_group(&mut child)?;
    anyhow::bail!("the helper process did not stop within {limit:?}");
}

/// A real `SIGINT` delivered to the supervisor stops the active fixture
/// process group and leaves no descendant behind.
#[rstest]
#[case::sync(Phase::Sync)]
#[case::workload(Phase::Workload)]
fn a_real_signal_stops_the_phase_and_its_descendants(#[case] phase: Phase) -> Result<()> {
    let sandbox = Sandbox::open().map_err(anyhow::Error::msg)?;
    let pid_file = sandbox.path("child.pid");
    let ready = sandbox.path("ready");
    let holding = holding_script(&pid_file, &ready);
    let idle = String::from("#!/bin/sh\nexit 0\n");
    let (rsync_body, ssh_body) = match phase {
        Phase::Sync => (holding, idle),
        Phase::Workload => (idle, holding),
    };
    let _rsync = sandbox
        .write_script("rsync-fixture", &rsync_body)
        .map_err(anyhow::Error::msg)?;
    let _ssh = sandbox
        .write_script("ssh-fixture", &ssh_body)
        .map_err(anyhow::Error::msg)?;
    let executable = std::env::current_exe()?;
    let mut child = Command::new(executable)
        .args([
            "--exact",
            "sync::tests::controlled_signals::real_signal_during_phase_helper_process",
            "--ignored",
            "--nocapture",
            "--test-threads=1",
        ])
        .env("MRIYA_TEST_SANDBOX_ROOT", sandbox.root().as_str())
        .env("MRIYA_TEST_SIGNAL_PHASE", phase.as_str())
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    if !wait_for_file(&ready, Duration::from_secs(10)) {
        let _killed = child.kill();
        anyhow::bail!("the fixture script never became ready");
    }
    let pid = i32::try_from(child.id())?;
    rustix::process::kill_process(
        rustix::process::Pid::from_raw(pid).ok_or_else(|| anyhow::anyhow!("invalid helper pid"))?,
        rustix::process::Signal::INT,
    )?;
    let output = wait_for_child(child, Duration::from_secs(15))?;
    ensure!(
        output.status.success(),
        "the helper must observe a clean cancellation: status {:?}; stdout: {}; stderr: {}",
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let descendant = read_pid(&pid_file).map_err(anyhow::Error::msg)?;
    wait_for_pid_gone(descendant).map_err(anyhow::Error::msg)?;
    Ok(())
}
