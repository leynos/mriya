//! Real-process tests for controlled sync and workload execution.
//!
//! Fixture `rsync` and `ssh` scripts stand in for the transports. Each script
//! spawns a descendant that holds the inherited stderr pipe and writes a ready
//! marker, so a stop can be delivered only after the phase is genuinely in
//! progress. A separate script executes the wrapped workload locally to verify
//! the completion protocol against real shell processes.
//!
//! Tests that prove a recorded descendant exited are gated to Linux, where the
//! process-existence probe can observe `/proc`; a stub on another host would
//! let the assertion pass without evidence.

#[cfg(target_os = "linux")]
use std::time::{Duration, Instant};

use rstest::rstest;

#[cfg(target_os = "linux")]
use super::controlled_helpers::{path_is_file, read_pid, wait_for_pid_gone};
#[cfg(unix)]
use super::controlled_support::local_workload_syncer;
#[cfg(target_os = "linux")]
use super::controlled_support::{holding_script, stop_when_ready};
use super::{
    controlled_support::{Sandbox, sandbox, sync_config},
    fixtures::networking,
};
#[cfg(target_os = "linux")]
use crate::run_control::StopReason;
use crate::{
    backend::InstanceNetworking,
    run_control::RunControl,
    sync::{ControlledCall, ProcessCommandRunner, SyncError, Syncer},
};

/// A signal during the sync phase stops the rsync group and its descendant.
#[cfg(target_os = "linux")]
#[rstest]
#[case::sigint(StopReason::Interrupted)]
#[case::sigterm(StopReason::Terminated)]
fn a_signal_during_sync_stops_the_rsync_group_and_returns_cancelled(
    #[from(sandbox)] sandbox_result: Result<Sandbox, String>,
    networking: InstanceNetworking,
    #[case] reason: StopReason,
) -> anyhow::Result<()> {
    let sandbox = sandbox_result.map_err(anyhow::Error::msg)?;
    let pid_file = sandbox.path("rsync-child.pid");
    let ready = sandbox.path("rsync-ready");
    let rsync = sandbox
        .write_script("rsync-fixture", &holding_script(&pid_file, &ready))
        .expect("the rsync fixture script should be written");
    let ssh = sandbox
        .write_script("ssh-fixture", "#!/bin/sh\nexit 0\n")
        .expect("the ssh fixture script should be written");
    let config = sync_config(&sandbox, &rsync, &ssh);
    let syncer = Syncer::new(config.clone(), ProcessCommandRunner).expect("the syncer builds");
    let destination = config.remote_destination(&networking);
    let source = camino::Utf8PathBuf::from(sandbox.root());
    let (control, stopper) = stop_when_ready(&ready, reason);
    let started = Instant::now();

    let result = syncer.sync_controlled(
        &source,
        &destination,
        &ControlledCall::new(&control, &mockable::DefaultEnv),
    );

    let elapsed = started.elapsed();
    let ready_seen = stopper.join().expect("the stopper thread should finish");
    anyhow::ensure!(ready_seen, "the rsync fixture must become ready");
    anyhow::ensure!(
        elapsed < Duration::from_secs(5),
        "sync stop took {elapsed:?}"
    );
    match result {
        Err(SyncError::Cancelled { reason: actual, .. }) => {
            anyhow::ensure!(actual == reason);
        }
        other => anyhow::bail!("expected SyncError::Cancelled, got {other:?}"),
    }
    let descendant = read_pid(&pid_file).expect("the fixture should record the descendant PID");
    wait_for_pid_gone(descendant).map_err(anyhow::Error::msg)?;
    Ok(())
}

/// A signal during the workload phase stops the SSH group and its descendant.
#[cfg(target_os = "linux")]
#[rstest]
#[case::sigint(StopReason::Interrupted)]
#[case::sigterm(StopReason::Terminated)]
fn a_signal_during_the_workload_stops_the_ssh_group_and_returns_cancelled(
    #[from(sandbox)] sandbox_result: Result<Sandbox, String>,
    networking: InstanceNetworking,
    #[case] reason: StopReason,
) -> anyhow::Result<()> {
    let sandbox = sandbox_result.map_err(anyhow::Error::msg)?;
    let pid_file = sandbox.path("ssh-child.pid");
    let ready = sandbox.path("ssh-ready");
    let rsync = sandbox
        .write_script("rsync-fixture", "#!/bin/sh\nexit 0\n")
        .expect("the rsync fixture script should be written");
    let ssh = sandbox
        .write_script("ssh-fixture", &holding_script(&pid_file, &ready))
        .expect("the ssh fixture script should be written");
    let config = sync_config(&sandbox, &rsync, &ssh);
    let syncer = Syncer::new(config, ProcessCommandRunner).expect("the syncer builds");
    let (control, stopper) = stop_when_ready(&ready, reason);
    let started = Instant::now();

    let result = syncer.run_remote_controlled(
        &networking,
        "echo hello",
        &ControlledCall::new(&control, &mockable::DefaultEnv),
    );

    let elapsed = started.elapsed();
    let ready_seen = stopper.join().expect("the stopper thread should finish");
    anyhow::ensure!(ready_seen, "the ssh fixture must become ready");
    anyhow::ensure!(
        elapsed < Duration::from_secs(5),
        "workload stop took {elapsed:?}"
    );
    match result {
        Err(SyncError::Cancelled { reason: actual, .. }) => {
            anyhow::ensure!(actual == reason);
        }
        other => anyhow::bail!("expected SyncError::Cancelled, got {other:?}"),
    }
    let descendant = read_pid(&pid_file).expect("the fixture should record the descendant PID");
    wait_for_pid_gone(descendant).map_err(anyhow::Error::msg)?;
    Ok(())
}

/// A run deadline during a phase stops its process group and descendant.
#[cfg(target_os = "linux")]
#[rstest]
#[case::sync(true)]
#[case::workload(false)]
fn a_run_deadline_during_a_phase_stops_the_group(
    #[from(sandbox)] sandbox_result: Result<Sandbox, String>,
    networking: InstanceNetworking,
    #[case] during_sync: bool,
) -> anyhow::Result<()> {
    let sandbox = sandbox_result.map_err(anyhow::Error::msg)?;
    let pid_file = sandbox.path("child.pid");
    let ready = sandbox.path("ready");
    let holding = holding_script(&pid_file, &ready);
    let (rsync_body, ssh_body) = if during_sync {
        (holding.as_str(), "#!/bin/sh\nexit 0\n")
    } else {
        ("#!/bin/sh\nexit 0\n", holding.as_str())
    };
    let rsync = sandbox
        .write_script("rsync-fixture", rsync_body)
        .expect("the rsync fixture script should be written");
    let ssh = sandbox
        .write_script("ssh-fixture", ssh_body)
        .expect("the ssh fixture script should be written");
    let config = sync_config(&sandbox, &rsync, &ssh);
    let syncer = Syncer::new(config.clone(), ProcessCommandRunner).expect("the syncer builds");
    let destination = config.remote_destination(&networking);
    let source = camino::Utf8PathBuf::from(sandbox.root());
    let control = RunControl::with_deadline(Instant::now() + Duration::from_secs(2));
    let started = Instant::now();

    let result = if during_sync {
        syncer
            .sync_controlled(
                &source,
                &destination,
                &ControlledCall::new(&control, &mockable::DefaultEnv),
            )
            .map(|()| None)
    } else {
        syncer
            .run_remote_controlled(
                &networking,
                "echo hello",
                &ControlledCall::new(&control, &mockable::DefaultEnv),
            )
            .map(Some)
    };

    let elapsed = started.elapsed();
    anyhow::ensure!(path_is_file(&ready), "the fixture phase must have started");
    anyhow::ensure!(
        elapsed < Duration::from_secs(5),
        "the deadline phase took {elapsed:?}"
    );
    match result {
        Err(SyncError::Cancelled { reason, .. }) => {
            anyhow::ensure!(reason == StopReason::TimedOut);
        }
        other => anyhow::bail!("expected a timeout cancellation, got {other:?}"),
    }
    let descendant = read_pid(&pid_file).expect("the fixture should record the descendant PID");
    wait_for_pid_gone(descendant).map_err(anyhow::Error::msg)?;
    Ok(())
}

/// A real workload exit status, including 255, is verified through the record.
#[cfg(unix)]
#[rstest]
fn real_workload_exit_statuses_are_verified_from_the_completion_record(
    #[from(sandbox)] sandbox_result: Result<Sandbox, String>,
    networking: InstanceNetworking,
) -> anyhow::Result<()> {
    let sandbox = sandbox_result.map_err(anyhow::Error::msg)?;
    let syncer = local_workload_syncer(&sandbox).expect("the local workload syncer builds");
    let control = RunControl::new();

    for status in [0, 7, 255] {
        let output = syncer
            .run_remote_controlled(
                &networking,
                &format!("exit {status}"),
                &ControlledCall::new(&control, &mockable::DefaultEnv),
            )
            .expect("the workload record must verify");
        anyhow::ensure!(
            output.exit_code == Some(status),
            "status {status}: got {:?}",
            output.exit_code
        );
    }
    Ok(())
}

/// Real workload output streams are captured while the record is withheld.
#[cfg(unix)]
#[rstest]
fn real_workload_output_is_preserved_around_the_completion_record(
    #[from(sandbox)] sandbox_result: Result<Sandbox, String>,
    networking: InstanceNetworking,
) -> anyhow::Result<()> {
    let sandbox = sandbox_result.map_err(anyhow::Error::msg)?;
    let syncer = local_workload_syncer(&sandbox).expect("the local workload syncer builds");
    let control = RunControl::new();

    let output = syncer
        .run_remote_controlled(
            &networking,
            "printf out; printf err >&2; exit 9",
            &ControlledCall::new(&control, &mockable::DefaultEnv),
        )
        .expect("the workload record must verify");

    anyhow::ensure!(output.exit_code == Some(9), "{:?}", output.exit_code);
    anyhow::ensure!(output.stdout == "out", "{:?}", output.stdout);
    anyhow::ensure!(output.stderr == "err", "{:?}", output.stderr);
    Ok(())
}

/// An SSH transport status of 255 without a record is typed transport failure.
#[cfg(unix)]
#[rstest]
fn a_transport_255_without_a_record_is_not_a_workload_status(
    #[from(sandbox)] sandbox_result: Result<Sandbox, String>,
    networking: InstanceNetworking,
) -> anyhow::Result<()> {
    let sandbox = sandbox_result.map_err(anyhow::Error::msg)?;
    let rsync = sandbox
        .write_script("rsync-fixture", "#!/bin/sh\nexit 0\n")
        .expect("the rsync fixture script should be written");
    let ssh = sandbox
        .write_script("ssh-transport", "#!/bin/sh\nexit 255\n")
        .expect("the ssh fixture script should be written");
    let config = sync_config(&sandbox, &rsync, &ssh);
    let syncer = Syncer::new(config, ProcessCommandRunner).expect("the syncer builds");

    let error = syncer
        .run_remote_controlled(
            &networking,
            "echo unreachable",
            &ControlledCall::new(&RunControl::new(), &mockable::DefaultEnv),
        )
        .expect_err("status 255 must be a transport failure");

    anyhow::ensure!(
        matches!(error, SyncError::Transport { .. }),
        "expected transport failure, got {error:?}"
    );
    Ok(())
}

/// A wrapper that exits zero without producing a record is transport failure.
#[cfg(unix)]
#[rstest]
fn a_missing_record_is_reported_as_transport_failure(
    #[from(sandbox)] sandbox_result: Result<Sandbox, String>,
    networking: InstanceNetworking,
) -> anyhow::Result<()> {
    let sandbox = sandbox_result.map_err(anyhow::Error::msg)?;
    let rsync = sandbox
        .write_script("rsync-fixture", "#!/bin/sh\nexit 0\n")
        .expect("the rsync fixture script should be written");
    let ssh = sandbox
        .write_script("ssh-no-record", "#!/bin/sh\nexit 0\n")
        .expect("the ssh fixture script should be written");
    let config = sync_config(&sandbox, &rsync, &ssh);
    let syncer = Syncer::new(config, ProcessCommandRunner).expect("the syncer builds");

    let error = syncer
        .run_remote_controlled(
            &networking,
            "echo lost",
            &ControlledCall::new(&RunControl::new(), &mockable::DefaultEnv),
        )
        .expect_err("a missing record must not verify");

    anyhow::ensure!(
        matches!(error, SyncError::Transport { .. }),
        "expected transport failure, got {error:?}"
    );
    Ok(())
}

/// The shared SSH options reach both the direct SSH argv and the rsync `--rsh`.
#[cfg(unix)]
#[rstest]
fn keepalive_options_are_shared_by_ssh_and_rsync(
    #[from(sandbox)] sandbox_result: Result<Sandbox, String>,
    networking: InstanceNetworking,
) -> anyhow::Result<()> {
    let sandbox = sandbox_result.map_err(anyhow::Error::msg)?;
    let rsync = sandbox
        .write_script("rsync-fixture", "#!/bin/sh\nexit 0\n")
        .expect("the rsync fixture script should be written");
    let ssh = sandbox
        .write_script("ssh-fixture", "#!/bin/sh\nexit 0\n")
        .expect("the ssh fixture script should be written");
    let config = sync_config(&sandbox, &rsync, &ssh);
    let syncer = Syncer::new(config.clone(), ProcessCommandRunner).expect("the syncer builds");
    let destination = config.remote_destination(&networking);
    let source = camino::Utf8PathBuf::from(sandbox.root());

    let ssh_args = syncer
        .build_ssh_args(&networking, "true", &mockable::DefaultEnv)
        .expect("the SSH arguments build");
    let ssh_text = ssh_args
        .iter()
        .map(|arg| arg.to_string_lossy().into_owned())
        .collect::<Vec<_>>();
    let rsync_args = syncer
        .build_rsync_args(&source, &destination, &mockable::DefaultEnv)
        .expect("the rsync arguments build");
    let remote_shell = super::fixtures::decoded_remote_shell(&rsync_args);
    for expected in [
        "ConnectTimeout=10",
        "ServerAliveInterval=15",
        "ServerAliveCountMax=3",
    ] {
        anyhow::ensure!(
            ssh_text.iter().any(|arg| arg == expected),
            "direct SSH is missing {expected}: {ssh_text:?}"
        );
        anyhow::ensure!(
            remote_shell.iter().any(|arg| arg == expected),
            "rsync --rsh is missing {expected}: {remote_shell:?}"
        );
    }
    Ok(())
}
