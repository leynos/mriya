//! Real-child tests for the controlled process runner.
//!
//! Each case starts a real shell through `StreamingCommandRunner`, waits for a
//! ready marker written by a descendant that holds the inherited stderr pipe,
//! and then records the stop on a shared `RunControl`. The assertions cover the
//! bounded return, the typed error, and the disappearance of the recorded
//! child and descendant process identifiers.

use std::{
    ffi::OsString,
    time::{Duration, Instant},
};

#[cfg(target_os = "linux")]
use camino::Utf8PathBuf;
use rstest::rstest;

#[cfg(target_os = "linux")]
use super::super::controlled_helpers::{path_is_file, read_pid, wait_for_file, wait_for_pid_gone};
use super::super::{
    controlled_helpers::path_exists,
    controlled_support::{Sandbox, sandbox},
};
use crate::{
    run_control::RunControl,
    sync::{CommandRunner as _, ControlledCommand, StreamingCommandRunner, SyncError},
};

/// Builds a script whose leader spawns a descendant that records its PID,
/// writes a ready marker while holding stderr open, and sleeps.
#[cfg(target_os = "linux")]
fn holding_descendant_script(marker: &Sandbox) -> (String, Utf8PathBuf, Utf8PathBuf) {
    let ready = marker.path("ready");
    let child_pid = marker.path("child.pid");
    let script = format!(
        "sh -c 'printf %s $$ > \"$0\"; printf ready > \"$1\"; sleep 60' \
         \"{pids}\" \"{ready}\" & wait",
        pids = child_pid.as_str(),
        ready = ready.as_str(),
    );
    (script, ready, child_pid)
}

/// Returns an instant a millisecond in the past.
fn past_deadline() -> Instant {
    Instant::now()
        .checked_sub(Duration::from_millis(1))
        .expect("the instant stays representable")
}

/// A stop recorded while a descendant holds the output pipe bounds the return,
/// returns `Cancelled`, and leaves neither process alive.
#[cfg(target_os = "linux")]
#[rstest]
fn a_stop_bounds_a_run_and_removes_a_descendant_holding_the_pipe(
    #[from(sandbox)] sandbox_result: Result<Sandbox, String>,
) {
    let sandbox = sandbox_result.expect("the sandbox fixture should build");
    let (script, ready, child_pid) = holding_descendant_script(&sandbox);
    let control = RunControl::new();
    let stop_control = control.clone();
    let stopper = std::thread::spawn(move || {
        let observed = wait_for_file(&ready, Duration::from_secs(5));
        let _recorded = stop_control.request_stop(crate::run_control::StopReason::Interrupted);
        observed
    });
    let runner = StreamingCommandRunner::default();
    let started = Instant::now();

    let result = runner.run_controlled(
        &ControlledCommand {
            program: "sh",
            args: &[OsString::from("-c"), OsString::from(script)],
            deadline: None,
        },
        &control,
    );
    let elapsed = started.elapsed();
    let observed = stopper.join().expect("the stopper thread should finish");

    assert!(observed, "the descendant must write its ready marker");
    assert!(
        elapsed < Duration::from_secs(5),
        "the controlled run must return promptly, took {elapsed:?}"
    );
    match result {
        Err(SyncError::Cancelled { .. }) => {}
        other => panic!("expected SyncError::Cancelled, got {other:?}"),
    }
    let descendant = read_pid(&child_pid).expect("the fixture should record the descendant PID");
    wait_for_pid_gone(descendant).expect("the descendant must be gone after the stop");
}

/// An expired per-call deadline stops the group and removes the descendant.
#[cfg(target_os = "linux")]
#[rstest]
fn a_deadline_stops_the_group_and_removes_the_descendant(
    #[from(sandbox)] sandbox_result: Result<Sandbox, String>,
) -> anyhow::Result<()> {
    let sandbox = sandbox_result.map_err(anyhow::Error::msg)?;
    let (script, ready, child_pid) = holding_descendant_script(&sandbox);
    let control = RunControl::new();
    let runner = StreamingCommandRunner::default();
    let deadline = Instant::now() + Duration::from_secs(3);
    let (sender, receiver) = std::sync::mpsc::channel();
    let worker = std::thread::spawn(move || {
        let result = runner.run_controlled(
            &ControlledCommand {
                program: "sh",
                args: &[OsString::from("-c"), OsString::from(script)],
                deadline: Some(deadline),
            },
            &control,
        );
        let _sent = sender.send((result, Instant::now()));
    });

    anyhow::ensure!(
        wait_for_file(&ready, Duration::from_secs(2)),
        "the descendant must become ready before the deadline fires"
    );
    let (result, finished) = receiver
        .recv_timeout(Duration::from_secs(5))
        .map_err(|error| anyhow::anyhow!("the deadline run must finish: {error}"))?;
    worker
        .join()
        .map_err(|_| anyhow::anyhow!("the worker thread panicked"))?;
    anyhow::ensure!(
        path_is_file(&ready),
        "the ready marker must remain after the deadline stop"
    );
    anyhow::ensure!(
        finished.saturating_duration_since(deadline) < Duration::from_secs(5),
        "the deadline stop must return promptly, finished at {finished:?} past {deadline:?}"
    );
    match result {
        Err(SyncError::DeadlineExceeded { .. }) => {}
        other => anyhow::bail!("expected SyncError::DeadlineExceeded, got {other:?}"),
    }
    let descendant = read_pid(&child_pid).map_err(anyhow::Error::msg)?;
    wait_for_pid_gone(descendant).map_err(anyhow::Error::msg)?;
    Ok(())
}

/// A stop recorded before the child starts means no process is spawned.
#[test]
fn an_already_recorded_stop_spawns_no_child() {
    let control = RunControl::new();
    let _recorded = control.request_stop(crate::run_control::StopReason::Terminated);
    let runner = StreamingCommandRunner::default();

    let result = runner.run_controlled(
        &ControlledCommand {
            program: "/bin/true",
            args: &[],
            deadline: None,
        },
        &control,
    );

    match result {
        Err(SyncError::Cancelled { reason, .. }) => {
            assert_eq!(reason, crate::run_control::StopReason::Terminated);
        }
        other => panic!("expected SyncError::Cancelled, got {other:?}"),
    }
}

/// An expired per-call deadline before spawn returns without starting a child.
#[cfg(unix)]
#[rstest]
fn a_deadline_before_spawn_starts_no_child(
    #[from(sandbox)] sandbox_result: Result<Sandbox, String>,
) {
    let sandbox = sandbox_result.expect("the sandbox fixture should build");
    let marker = sandbox.path("spawned");
    let script = format!("printf spawned > '{}'", marker.as_str());
    let control = RunControl::new();
    let runner = StreamingCommandRunner::default();
    let deadline = past_deadline();

    let result = runner.run_controlled(
        &ControlledCommand {
            program: "sh",
            args: &[OsString::from("-c"), OsString::from(script)],
            deadline: Some(deadline),
        },
        &control,
    );

    assert!(matches!(result, Err(SyncError::DeadlineExceeded { .. })));
    assert!(
        !path_exists(&marker),
        "no child may run after the deadline passed"
    );
}

/// An expired run deadline before spawn reports the recorded timeout without a child.
#[cfg(unix)]
#[rstest]
fn a_control_timeout_before_spawn_starts_no_child(
    #[from(sandbox)] sandbox_result: Result<Sandbox, String>,
) {
    let sandbox = sandbox_result.expect("the sandbox fixture should build");
    let marker = sandbox.path("spawned");
    let script = format!("printf spawned > '{}'", marker.as_str());
    let control = RunControl::with_deadline(past_deadline());
    let runner = StreamingCommandRunner::default();

    let result = runner.run_controlled(
        &ControlledCommand {
            program: "sh",
            args: &[OsString::from("-c"), OsString::from(script)],
            deadline: None,
        },
        &control,
    );

    match result {
        Err(SyncError::Cancelled { reason, .. }) => {
            assert_eq!(reason, crate::run_control::StopReason::TimedOut);
        }
        other => panic!("expected SyncError::Cancelled, got {other:?}"),
    }
    assert!(
        !path_exists(&marker),
        "no child may run after the run timeout passed"
    );
}
