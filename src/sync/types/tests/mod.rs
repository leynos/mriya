//! Unit tests for forwarder joining and deadline comparison.
//!
//! The scripted-reader capture cases live in `forwarding_tests.rs`, kept
//! separate so both files stay under the module size limit. These cases pin
//! when a forwarder join is accepted, rejected or detached.

mod cancellation;

use std::time::{Duration, Instant};

use rstest::rstest;

use super::process::{
    CaptureOutcome,
    ForwarderWait,
    collect_output,
    completed_in_time,
    join_forwarder,
    wait_for_forwarder,
};
use crate::sync::SyncError;

/// A stdout error with an empty note keeps the stderr survivor warning.
#[test]
fn collect_output_merges_the_other_streams_cleanup_note() {
    let stdout = Err(SyncError::DeadlineExceeded {
        program: String::from("ssh"),
        stop_note: String::new(),
    });
    let stderr = Err(SyncError::DeadlineExceeded {
        program: String::from("ssh"),
        stop_note: String::from(
            " (output forwarder did not finish; a descendant may remain alive)",
        ),
    });

    let err = collect_output(None, stdout, stderr).expect_err("both joins failed");

    match err {
        SyncError::DeadlineExceeded { stop_note, .. } => assert!(
            stop_note.contains("descendant may remain alive"),
            "the stderr warning must survive the stdout error: {stop_note:?}"
        ),
        other => panic!("expected SyncError::DeadlineExceeded, got {other:?}"),
    }
}

/// Builds an already-finished forwarder and the wait that observes it.
fn finished_forwarder(
    deadline: Instant,
) -> (
    std::thread::JoinHandle<Result<CaptureOutcome, SyncError>>,
    ForwarderWait<'static>,
) {
    let handle = std::thread::spawn(|| {
        Ok(CaptureOutcome {
            text: String::from("captured"),
            truncated: false,
        })
    });
    while !handle.is_finished() {
        std::thread::yield_now();
    }
    let wait = ForwarderWait {
        program: "scripted",
        stream_name: "stdout",
        deadline: Some(deadline),
        scope: None,
    };
    (handle, wait)
}

/// A finished forwarder observed inside the deadline yields its capture.
#[test]
fn a_finished_forwarder_before_the_deadline_is_accepted() {
    let (handle, wait) = finished_forwarder(Instant::now() + Duration::from_secs(30));

    let captured = join_forwarder(Some(handle), &wait)
        .expect("a finished forwarder inside the deadline should be accepted");
    assert_eq!(captured.text, "captured");
}

/// A finished forwarder observed at the deadline is rejected.
///
/// This is the branch the polling loop could otherwise accept without a kill:
/// the forwarder is already finished when the deadline check runs.
#[test]
fn a_finished_forwarder_observed_at_the_deadline_is_rejected() {
    let (handle, wait) = finished_forwarder(Instant::now());

    assert!(
        matches!(
            join_forwarder(Some(handle), &wait),
            Err(SyncError::DeadlineExceeded { .. })
        ),
        "an observation at the deadline must not be a success"
    );
}

/// A forwarder still holding its pipe is detached with the survivor warning.
///
/// The thread waits on a channel that the test releases only after the
/// assertion, so no real descendant or scheduling delay is involved. The
/// integration tests in `sync::tests::streaming` cannot prove this note
/// deterministically: their absolute deadline may expire before the child is
/// spawned, and the runner then correctly returns an empty note.
#[test]
fn a_forwarder_that_never_finishes_is_detached_with_a_warning() {
    let (sender, receiver) = std::sync::mpsc::channel::<()>();
    let handle = std::thread::spawn(move || {
        // The receive error is expected: the test drops the sender to release
        // the thread after the assertion.
        let _received = receiver.recv();
        Ok::<CaptureOutcome, SyncError>(CaptureOutcome {
            text: String::from("late"),
            truncated: false,
        })
    });
    let wait = ForwarderWait {
        program: "scripted",
        stream_name: "stdout",
        deadline: None,
        scope: None,
    };

    let (captured, stop_note) =
        wait_for_forwarder(handle, &wait).expect("the bounded wait itself should succeed");

    assert!(
        captured.text.is_empty(),
        "a detached forwarder has no capture to report"
    );
    assert!(
        stop_note.contains("descendant may remain alive"),
        "the survivor warning must be reported: {stop_note:?}"
    );
    // Releasing the sender lets the parked thread finish instead of leaking it
    // for the rest of the test binary's life.
    drop(sender);
}

/// A forwarder that finishes inside the cleanup grace is joined normally.
#[test]
fn a_forwarder_finishing_within_the_grace_is_joined() {
    let handle = std::thread::spawn(|| {
        Ok::<CaptureOutcome, SyncError>(CaptureOutcome {
            text: String::from("captured"),
            truncated: false,
        })
    });
    let wait = ForwarderWait {
        program: "scripted",
        stream_name: "stdout",
        deadline: None,
        scope: None,
    };

    let (captured, stop_note) =
        wait_for_forwarder(handle, &wait).expect("the graceful join should succeed");

    assert_eq!(captured.text, "captured");
    assert!(
        stop_note.is_empty(),
        "a joined forwarder needs no survivor warning: {stop_note:?}"
    );
}

/// A completion observed strictly before the deadline is accepted; one
/// observed at or after it is not.
#[rstest]
#[case::before(9, 10, true)]
#[case::at_the_deadline(10, 10, false)]
#[case::after(11, 10, false)]
fn completion_is_accepted_only_before_the_deadline(
    #[case] observed_ms: u64,
    #[case] deadline_ms: u64,
    #[case] expected: bool,
) {
    let base = Instant::now();

    assert_eq!(
        completed_in_time(
            base + Duration::from_millis(observed_ms),
            base + Duration::from_millis(deadline_ms)
        ),
        expected
    );
}
