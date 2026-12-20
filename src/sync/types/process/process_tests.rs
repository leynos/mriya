//! Classification tests for the captured process runner's error paths.
//!
//! A started command must never be reported as a spawn failure, because the
//! init format marker is cleared only for a failure that proves `mkfs` did not
//! start. These tests pin the boundary between starting the child and waiting
//! for it, using an injected wait step for the post-start case.

use std::{io, process::Command};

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
