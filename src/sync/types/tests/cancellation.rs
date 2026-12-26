//! Cancellation-specific bounds and stop-note reporting.
//!
//! These cases pin the behaviour that differs from a declared deadline: an
//! unbounded drain is bounded by cancellation, and the error must say so.

use std::{
    process::Command,
    time::{Duration, Instant},
};

use super::super::process::{
    CaptureOutcome,
    ForwarderWait,
    RunResultParts,
    compose_run_result,
    join_forwarder,
};
use crate::{
    cancel::{CancelHandle, Signal},
    sync::SyncError,
};

/// A cancelled scope bounds an otherwise unbounded join.
///
/// The parked thread holds its pipe until the test releases it after the
/// assertion, so the survivor warning is proven without a real descendant.
/// Cancellation is not a deadline, so the error must say the operation was
/// cancelled rather than claim a lifetime expired.
#[test]
fn a_cancelled_scope_detaches_an_unbounded_forwarder() {
    let (sender, receiver) = std::sync::mpsc::channel::<()>();
    let handle = std::thread::spawn(move || {
        let _received = receiver.recv();
        Ok::<CaptureOutcome, SyncError>(CaptureOutcome {
            text: String::from("late"),
            truncated: false,
        })
    });
    let (cancel, cancellation) = CancelHandle::channel(crate::sync::kill_active_children);
    cancel.cancel(Signal::Interrupt);
    let wait = ForwarderWait {
        program: "scripted",
        stream_name: "stdout",
        deadline: None,
        scope: cancellation.scope(),
    };

    let started = Instant::now();
    let error = join_forwarder(Some(handle), &wait).expect_err("a detached drain is an error");

    assert!(
        started.elapsed() < Duration::from_secs(5),
        "cancellation must bound the drain"
    );
    match error {
        SyncError::Cancelled { stop_note, .. } => assert!(
            stop_note.contains("descendant may remain alive"),
            "the survivor warning must be reported: {stop_note:?}"
        ),
        other => panic!("expected SyncError::Cancelled, got {other:?}"),
    }
    drop(sender);
}

/// A group-stop note from a cancelled spawn race is reported, not dropped.
///
/// `compose_run_result` is driven directly because a refused or failed group
/// signal is not deterministic against a real child. A successful leader exit
/// with a non-empty note must still surface the possible survivor.
#[test]
fn a_cancelled_spawn_race_reports_its_group_stop_note() {
    let status = Command::new("true")
        .status()
        .expect("the probe command should run");

    let error = compose_run_result(
        "ssh",
        RunResultParts {
            status: Ok(status),
            stdout: Ok(CaptureOutcome {
                text: String::from("captured"),
                truncated: false,
            }),
            stderr: Ok(CaptureOutcome::default()),
        },
        String::from(" (refused to signal process group 0: not an ordinary group ID)"),
    )
    .expect_err("a survivor note must not be discarded");

    match error {
        SyncError::Cancelled { program, stop_note } => {
            assert_eq!(program, "ssh");
            assert!(
                stop_note.contains("refused to signal process group 0"),
                "the group-stop note must survive: {stop_note:?}"
            );
        }
        other => panic!("expected SyncError::Cancelled, got {other:?}"),
    }
}
