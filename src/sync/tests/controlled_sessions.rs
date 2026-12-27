//! Real-process tests for controlled sync and workload execution.
//!
//! Fixture `rsync` and `ssh` scripts stand in for the transports. Each script
//! spawns a descendant that holds the inherited stderr pipe and writes a ready
//! marker, so a stop can be delivered only after the phase is genuinely in
//! progress. A separate script executes the wrapped workload locally to verify
//! the completion protocol against real shell processes.

use std::{
    net::{IpAddr, Ipv4Addr},
    path::Path,
    time::{Duration, Instant},
};

use cap_std::{
    ambient_authority,
    fs::{Dir, Permissions, PermissionsExt as _},
};
use tempfile::TempDir;

use super::controlled_helpers::{read_pid, wait_for_file, wait_for_pid_gone};
use crate::{
    backend::InstanceNetworking,
    run_control::{RunControl, StopReason},
    sync::{ControlledCall, ProcessCommandRunner, SyncConfig, SyncError, Syncer},
};

/// Builds a networking target aimed at the fixture scripts.
fn networking() -> InstanceNetworking {
    InstanceNetworking {
        public_ip: IpAddr::V4(Ipv4Addr::LOCALHOST),
        ssh_port: 2222,
    }
}

/// Writes an executable script into the sandbox and returns its path string.
fn write_script(sandbox: &TempDir, name: &str, body: &str) -> String {
    let dir = Dir::open_ambient_dir(sandbox.path(), ambient_authority())
        .expect("the sandbox should open");
    dir.write(name, body.as_bytes())
        .expect("the fixture script should be written");
    dir.set_permissions(name, Permissions::from_mode(0o755))
        .expect("the fixture script should be executable");
    sandbox
        .path()
        .join(name)
        .to_str()
        .expect("the sandbox path is UTF-8")
        .to_owned()
}

/// Builds a sync configuration using the fixture scripts and sandbox path.
fn config(sandbox: &TempDir, rsync: &str, ssh: &str) -> SyncConfig {
    SyncConfig {
        rsync_bin: rsync.to_owned(),
        ssh_bin: ssh.to_owned(),
        ssh_user: String::from("ubuntu"),
        remote_path: sandbox
            .path()
            .to_str()
            .expect("the sandbox path is UTF-8")
            .to_owned(),
        ssh_batch_mode: true,
        ssh_strict_host_key_checking: false,
        ssh_known_hosts_file: String::from("/dev/null"),
        ssh_identity_file: None,
        volume_mount_path: String::from("/mriya"),
        route_build_caches: false,
        create_cache_directories: false,
    }
}

/// Builds a fixture script whose leader starts a descendant holding the
/// inherited pipe, records the descendant PID, writes a ready marker, and
/// sleeps until killed.
fn holding_script(pid_file: &Path, ready: &Path) -> String {
    format!(
        "#!/bin/sh\nsh -c 'printf %s $$ > \"$0\"; printf ready > \"$1\"; sleep 60' '{pid}' '{ready}' &\nwait\n",
        pid = pid_file.display(),
        ready = ready.display(),
    )
}

/// Runs a controlled phase and requests `reason` once the fixture is ready.
fn stop_when_ready(
    ready: &Path,
    reason: StopReason,
) -> (RunControl, std::thread::JoinHandle<bool>) {
    let control = RunControl::new();
    let stopper_control = control.clone();
    let ready_path = ready.to_path_buf();
    let handle = std::thread::spawn(move || {
        let observed = wait_for_file(&ready_path, Duration::from_secs(5));
        let _recorded = stopper_control.request_stop(reason);
        observed
    });
    (control, handle)
}

/// A signal during the sync phase stops the rsync group and its descendant.
#[rstest::rstest]
#[case::sigint(StopReason::Interrupted)]
#[case::sigterm(StopReason::Terminated)]
fn a_signal_during_sync_stops_the_rsync_group_and_returns_cancelled(#[case] reason: StopReason) {
    let sandbox = TempDir::new().expect("the sandbox should be created");
    let pid_file = sandbox.path().join("rsync-child.pid");
    let ready = sandbox.path().join("rsync-ready");
    let rsync = write_script(
        &sandbox,
        "rsync-fixture",
        &holding_script(&pid_file, &ready),
    );
    let ssh = write_script(&sandbox, "ssh-fixture", "#!/bin/sh\nexit 0\n");
    let config = config(&sandbox, &rsync, &ssh);
    let syncer = Syncer::new(config.clone(), ProcessCommandRunner).expect("the syncer builds");
    let destination = config.remote_destination(&networking());
    let source = camino::Utf8PathBuf::from_path_buf(sandbox.path().to_path_buf())
        .expect("the sandbox path is UTF-8");
    let (control, stopper) = stop_when_ready(&ready, reason);
    let started = Instant::now();

    let result = syncer.sync_controlled(
        &source,
        &destination,
        &ControlledCall::new(&control, &mockable::DefaultEnv),
    );

    let elapsed = started.elapsed();
    let ready_seen = stopper.join().expect("the stopper thread should finish");
    assert!(ready_seen, "the rsync fixture must become ready");
    assert!(
        elapsed < Duration::from_secs(5),
        "sync stop took {elapsed:?}"
    );
    match result {
        Err(SyncError::Cancelled { reason: actual, .. }) => {
            assert_eq!(actual, reason);
        }
        other => panic!("expected SyncError::Cancelled, got {other:?}"),
    }
    let descendant = read_pid(&pid_file);
    wait_for_pid_gone(descendant);
}

/// A signal during the workload phase stops the SSH group and its descendant.
#[rstest::rstest]
#[case::sigint(StopReason::Interrupted)]
#[case::sigterm(StopReason::Terminated)]
fn a_signal_during_the_workload_stops_the_ssh_group_and_returns_cancelled(
    #[case] reason: StopReason,
) {
    let sandbox = TempDir::new().expect("the sandbox should be created");
    let pid_file = sandbox.path().join("ssh-child.pid");
    let ready = sandbox.path().join("ssh-ready");
    let rsync = write_script(&sandbox, "rsync-fixture", "#!/bin/sh\nexit 0\n");
    let ssh = write_script(&sandbox, "ssh-fixture", &holding_script(&pid_file, &ready));
    let config = config(&sandbox, &rsync, &ssh);
    let syncer = Syncer::new(config, ProcessCommandRunner).expect("the syncer builds");
    let (control, stopper) = stop_when_ready(&ready, reason);
    let started = Instant::now();

    let result = syncer.run_remote_controlled(
        &networking(),
        "echo hello",
        &ControlledCall::new(&control, &mockable::DefaultEnv),
    );

    let elapsed = started.elapsed();
    let ready_seen = stopper.join().expect("the stopper thread should finish");
    assert!(ready_seen, "the ssh fixture must become ready");
    assert!(
        elapsed < Duration::from_secs(5),
        "workload stop took {elapsed:?}"
    );
    match result {
        Err(SyncError::Cancelled { reason: actual, .. }) => {
            assert_eq!(actual, reason);
        }
        other => panic!("expected SyncError::Cancelled, got {other:?}"),
    }
    let descendant = read_pid(&pid_file);
    wait_for_pid_gone(descendant);
}

/// A run deadline during a phase stops its process group and descendant.
#[rstest::rstest]
#[case::sync(true)]
#[case::workload(false)]
fn a_run_deadline_during_a_phase_stops_the_group(#[case] during_sync: bool) {
    let sandbox = TempDir::new().expect("the sandbox should be created");
    let pid_file = sandbox.path().join("child.pid");
    let ready = sandbox.path().join("ready");
    let holding = holding_script(&pid_file, &ready);
    let (rsync_body, ssh_body) = if during_sync {
        (holding.as_str(), "#!/bin/sh\nexit 0\n")
    } else {
        ("#!/bin/sh\nexit 0\n", holding.as_str())
    };
    let rsync = write_script(&sandbox, "rsync-fixture", rsync_body);
    let ssh = write_script(&sandbox, "ssh-fixture", ssh_body);
    let config = config(&sandbox, &rsync, &ssh);
    let syncer = Syncer::new(config.clone(), ProcessCommandRunner).expect("the syncer builds");
    let destination = config.remote_destination(&networking());
    let source = camino::Utf8PathBuf::from_path_buf(sandbox.path().to_path_buf())
        .expect("the sandbox path is UTF-8");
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
                &networking(),
                "echo hello",
                &ControlledCall::new(&control, &mockable::DefaultEnv),
            )
            .map(Some)
    };

    let elapsed = started.elapsed();
    assert!(ready.is_file(), "the fixture phase must have started");
    assert!(
        elapsed < Duration::from_secs(5),
        "the deadline phase took {elapsed:?}"
    );
    match result {
        Err(SyncError::Cancelled { reason, .. }) => {
            assert_eq!(reason, StopReason::TimedOut);
        }
        other => panic!("expected a timeout cancellation, got {other:?}"),
    }
    let descendant = read_pid(&pid_file);
    wait_for_pid_gone(descendant);
}

/// Builds a syncer whose SSH fixture runs the wrapped workload locally.
fn local_workload_syncer(sandbox: &TempDir) -> Syncer<ProcessCommandRunner> {
    let rsync = write_script(sandbox, "rsync-fixture", "#!/bin/sh\nexit 0\n");
    let ssh = write_script(
        sandbox,
        "ssh-local",
        "#!/bin/sh\nfor last do :; done\nexec sh -c \"$last\"\n",
    );
    let config = config(sandbox, &rsync, &ssh);
    Syncer::new(config, ProcessCommandRunner).expect("the syncer builds")
}

/// A real workload exit status, including 255, is verified through the record.
#[test]
fn real_workload_exit_statuses_are_verified_from_the_completion_record() {
    let sandbox = TempDir::new().expect("the sandbox should be created");
    let syncer = local_workload_syncer(&sandbox);
    let control = RunControl::new();

    for status in [0, 7, 255] {
        let output = syncer
            .run_remote_controlled(
                &networking(),
                &format!("exit {status}"),
                &ControlledCall::new(&control, &mockable::DefaultEnv),
            )
            .expect("the workload record must verify");
        assert_eq!(output.exit_code, Some(status), "status {status}");
    }
}

/// Real workload output streams are captured while the record is withheld.
#[test]
fn real_workload_output_is_preserved_around_the_completion_record() {
    let sandbox = TempDir::new().expect("the sandbox should be created");
    let syncer = local_workload_syncer(&sandbox);
    let control = RunControl::new();

    let output = syncer
        .run_remote_controlled(
            &networking(),
            "printf out; printf err >&2; exit 9",
            &ControlledCall::new(&control, &mockable::DefaultEnv),
        )
        .expect("the workload record must verify");

    assert_eq!(output.exit_code, Some(9));
    assert_eq!(output.stdout, "out");
    assert_eq!(output.stderr, "err");
}

/// An SSH transport status of 255 without a record is typed transport failure.
#[test]
fn a_transport_255_without_a_record_is_not_a_workload_status() {
    let sandbox = TempDir::new().expect("the sandbox should be created");
    let rsync = write_script(&sandbox, "rsync-fixture", "#!/bin/sh\nexit 0\n");
    let ssh = write_script(&sandbox, "ssh-transport", "#!/bin/sh\nexit 255\n");
    let config = config(&sandbox, &rsync, &ssh);
    let syncer = Syncer::new(config, ProcessCommandRunner).expect("the syncer builds");

    let error = syncer
        .run_remote_controlled(
            &networking(),
            "echo unreachable",
            &ControlledCall::new(&RunControl::new(), &mockable::DefaultEnv),
        )
        .expect_err("status 255 must be a transport failure");

    assert!(
        matches!(error, SyncError::Transport { .. }),
        "expected transport failure, got {error:?}"
    );
}

/// A wrapper that exits zero without producing a record is transport failure.
#[test]
fn a_missing_record_is_reported_as_transport_failure() {
    let sandbox = TempDir::new().expect("the sandbox should be created");
    let rsync = write_script(&sandbox, "rsync-fixture", "#!/bin/sh\nexit 0\n");
    let ssh = write_script(&sandbox, "ssh-no-record", "#!/bin/sh\nexit 0\n");
    let config = config(&sandbox, &rsync, &ssh);
    let syncer = Syncer::new(config, ProcessCommandRunner).expect("the syncer builds");

    let error = syncer
        .run_remote_controlled(
            &networking(),
            "echo lost",
            &ControlledCall::new(&RunControl::new(), &mockable::DefaultEnv),
        )
        .expect_err("a missing record must not verify");

    assert!(
        matches!(error, SyncError::Transport { .. }),
        "expected transport failure, got {error:?}"
    );
}

/// The shared SSH options reach both the direct SSH argv and the rsync `--rsh`.
#[test]
fn keepalive_options_are_shared_by_ssh_and_rsync() {
    let sandbox = TempDir::new().expect("the sandbox should be created");
    let rsync = write_script(&sandbox, "rsync-fixture", "#!/bin/sh\nexit 0\n");
    let ssh = write_script(&sandbox, "ssh-fixture", "#!/bin/sh\nexit 0\n");
    let config = config(&sandbox, &rsync, &ssh);
    let syncer = Syncer::new(config.clone(), ProcessCommandRunner).expect("the syncer builds");
    let destination = config.remote_destination(&networking());
    let source = camino::Utf8PathBuf::from_path_buf(sandbox.path().to_path_buf())
        .expect("the sandbox path is UTF-8");

    let ssh_args = syncer
        .build_ssh_args(&networking(), "true", &mockable::DefaultEnv)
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
        assert!(
            ssh_text.iter().any(|arg| arg == expected),
            "direct SSH is missing {expected}: {ssh_text:?}"
        );
        assert!(
            remote_shell.iter().any(|arg| arg == expected),
            "rsync --rsh is missing {expected}: {remote_shell:?}"
        );
    }
}
