//! Classification tests for the captured process runner's error paths.
//!
//! A started command must never be reported as a spawn failure, because the
//! init format marker is cleared only for a failure that proves `mkfs` did not
//! start. These tests pin the boundary between starting the child and waiting
//! for it, using an injected wait step for the post-start case.

use std::{ffi::OsString, io, process::Command};

use super::{ProcessCommandRunner, run_captured, wait_error};
use crate::sync::{CommandRunner, SyncError};

/// A program that cannot be started remains a spawn failure.
#[test]
fn a_missing_program_is_a_spawn_failure() {
    let error = ProcessCommandRunner
        .run("definitely-not-a-real-binary-xyz", &[])
        .expect_err("a missing program must fail to start");

    assert!(
        matches!(error, SyncError::Spawn { .. }),
        "only a start failure is a spawn error: {error:?}"
    );
}

/// A failure after the child started is a wait failure, not a spawn failure.
#[test]
fn a_post_start_wait_failure_is_a_wait_failure() {
    let mut command = Command::new("sh");
    command.args(["-c", "exit 0"]);

    let error = run_captured("sh", &mut command, |program, _child| {
        Err(wait_error(program, &io::Error::other("wait failed")))
    })
    .expect_err("the injected wait failure must surface");

    match error {
        SyncError::Wait {
            program,
            message,
            stop_note,
        } => {
            assert_eq!(program, "sh");
            assert!(message.contains("wait failed"), "{message}");
            assert!(stop_note.is_empty(), "{stop_note:?}");
        }
        other => panic!("a post-start failure must be SyncError::Wait: {other:?}"),
    }
}

/// The runner still captures stdout, stderr, and the exit status.
#[test]
fn a_captured_run_keeps_its_output_and_status() {
    let output = ProcessCommandRunner
        .run(
            "sh",
            &["-c".into(), "printf out; printf err >&2; exit 3".into()],
        )
        .expect("the script should run");

    assert_eq!(output.code, Some(3));
    assert_eq!(output.stdout, "out");
    assert_eq!(output.stderr, "err");
}

/// A failed deadline stop leaves the leader registered after the runner
/// returns, so a later cancellation sweep can retry and reap it.
#[cfg(target_os = "linux")]
#[test]
fn a_failed_deadline_stop_keeps_the_leader_registered_after_the_runner_returns() {
    use std::{
        cell::Cell,
        time::{Duration, Instant},
    };

    use crate::sync::registry::{
        registration_exists,
        registration_is_retained_unreaped,
        terminate_registered_child,
        terminate_registered_child_with_failed_stop,
    };

    let observed_id = Cell::new(None);
    let result = super::run_streaming_with_stop(
        super::StreamingRequest {
            program: "sleep",
            args: &["30".into()],
            deadline: Some(Instant::now() + Duration::from_millis(50)),
            scope: None,
        },
        &|id| {
            observed_id.set(Some(id));
            terminate_registered_child_with_failed_stop(id, "failed deadline stop")
        },
    );
    let error = result.expect_err("the deadline must fail the run");
    let SyncError::DeadlineExceeded {
        program, stop_note, ..
    } = error
    else {
        panic!("expected a deadline failure, got {error:?}");
    };
    assert_eq!(program, "sleep");
    assert!(
        stop_note.contains("failed deadline stop"),
        "the failed stop note must reach the caller: {stop_note:?}"
    );
    let id = observed_id
        .get()
        .expect("the deadline stop named the child");
    assert!(
        registration_is_retained_unreaped(id),
        "the unreaped leader must stay registered after the runner returns"
    );

    let retried = terminate_registered_child(id);
    assert!(
        retried.contains("failed deadline stop"),
        "the earlier warning must remain: {retried:?}"
    );
    assert!(
        !registration_exists(id),
        "a successful retry must release and prune the retained registration"
    );
}

/// A stopped command whose descendant keeps stderr open must still return
/// promptly; the completion filter cannot wait for EOF on a pipe a killed
/// group did not close.
#[cfg(target_os = "linux")]
#[test]
fn a_stopped_command_with_a_held_stderr_pipe_returns_promptly() {
    use std::time::{Duration, Instant};

    use crate::sync::ControlledCommand;

    let control = crate::run_control::RunControl::new();
    let deadline = Instant::now() + Duration::from_millis(1);
    let started = Instant::now();
    let result = super::run_streaming_controlled(
        &ControlledCommand {
            program: "sh",
            args: &[OsString::from("-c"), OsString::from("sleep 30 & wait")],
            deadline: Some(deadline),
        },
        None,
        &control,
    );
    let elapsed = started.elapsed();
    let error = result.expect_err("the deadline must fail the held-pipe command");
    assert!(
        matches!(error, SyncError::DeadlineExceeded { .. }),
        "expected a deadline failure: {error:?}"
    );
    assert!(
        elapsed < Duration::from_secs(5),
        "the stopped group must not hold the completion filter open: {elapsed:?}"
    );
}
