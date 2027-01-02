//! Cancellation and signal-race cases for composed run outcomes.
//!
//! These tests cover a stop recorded before, during, or after teardown: the
//! first stop status is preserved, a racing step failure stays visible, and a
//! verified cleanup never hides an interruption.

use super::{FakeError, cleanup_failure, ledger, observed};
use crate::{cancel::CancelHandle, cleanup::CleanupReport, run::finish::*};

#[test]
fn a_cancelled_run_with_verified_cleanup_reports_the_signal() {
    let ledger = ledger();
    let (handle, cancellation) = CancelHandle::channel(crate::sync::kill_active_children);
    handle.cancel(Signal::Interrupt);

    let error: RunError<FakeError> = finish_cancelled(
        &ledger,
        CancelledContext {
            primary: None,
            warnings: Vec::new(),
        },
        &cancellation,
        CleanupOutcome::Completed(CleanupReport::default()),
    );

    let RunError::Cancelled(cancelled) = error else {
        panic!("expected a cancellation, got {error:?}");
    };
    assert_eq!(
        cancelled.signal,
        crate::cancel::Signal::Interrupt,
        "the interruption must be recorded as SIGINT"
    );
    assert!(
        cancelled.cleanup.is_none(),
        "a verified cleanup must not carry a cleanup failure"
    );
}

/// A step failure that raced the signal is kept as a note when cleanup
/// verified: the cancellation has no primary field in that case.
#[test]
fn a_cancelled_run_keeps_a_racing_step_failure_as_a_note() {
    let ledger = ledger();
    let (handle, cancellation) = CancelHandle::channel(crate::sync::kill_active_children);
    handle.cancel(Signal::Interrupt);

    let error: RunError<FakeError> = finish_cancelled(
        &ledger,
        CancelledContext {
            primary: Some(RunError::provision(FakeError)),
            warnings: Vec::new(),
        },
        &cancellation,
        CleanupOutcome::Completed(CleanupReport::default()),
    );

    let RunError::Cancelled(cancelled) = error else {
        panic!("expected a cancellation, got {error:?}");
    };
    assert!(
        cancelled.warnings.iter().any(|warning| matches!(
            warning,
            RunWarning::StepFailedDuringSignal { message }
                if message.contains("fake backend failure")
        )),
        "the racing failure must be reported: {:?}",
        cancelled.warnings
    );
}

/// When cleanup also failed, the racing step failure is preserved as the
/// cleanup failure's primary rather than only as a note.
#[test]
fn a_cancelled_run_keeps_a_racing_step_failure_as_the_primary() {
    let ledger = ledger();
    let (handle, cancellation) = CancelHandle::channel(crate::sync::kill_active_children);
    handle.cancel(Signal::Terminate);

    let error: RunError<FakeError> = finish_cancelled(
        &ledger,
        CancelledContext {
            primary: Some(RunError::provision(FakeError)),
            warnings: Vec::new(),
        },
        &cancellation,
        CleanupOutcome::Failed(cleanup_failure()),
    );

    let RunError::Cancelled(cancelled) = error else {
        panic!("expected a cancellation, got {error:?}");
    };
    let cleanup = cancelled.cleanup.as_deref().expect("cleanup failed");
    let primary = cleanup.primary.as_ref().expect("the racing failure");
    assert!(
        primary.to_string().contains("fake backend failure"),
        "{primary}"
    );
}

#[test]
fn a_cancelled_run_with_failed_cleanup_reports_both() {
    let ledger = ledger();
    let (handle, cancellation) = CancelHandle::channel(crate::sync::kill_active_children);
    handle.cancel(Signal::Terminate);

    let error: RunError<FakeError> = finish_cancelled(
        &ledger,
        CancelledContext {
            primary: None,
            warnings: vec![RunWarning::Other(String::from("cache release failed"))],
        },
        &cancellation,
        CleanupOutcome::Failed(cleanup_failure()),
    );

    let RunError::Cancelled(cancelled) = error else {
        panic!("expected a cancellation, got {error:?}");
    };
    assert_eq!(
        cancelled.signal,
        crate::cancel::Signal::Terminate,
        "the termination must be recorded as SIGTERM"
    );
    assert!(
        cancelled.cleanup.is_some(),
        "a failed cleanup must be reported with the cancellation"
    );
}

#[test]
fn a_successful_run_with_failed_cleanup_is_a_teardown_failure() {
    let ledger = ledger();
    let cancellation = Cancellation::never();

    let error: RunError<FakeError> = finish_success(
        &ledger,
        RunCompletion {
            observed: observed(),
            warnings: vec![RunWarning::Other(String::from("cache release failed"))],
        },
        &cancellation,
        CleanupOutcome::Failed(cleanup_failure()),
    )
    .expect_err("a failed cleanup must surface");

    let RunError::Teardown {
        completed,
        warnings,
        ..
    } = &error
    else {
        panic!("expected a teardown failure, got {error:?}");
    };
    assert_eq!(
        completed.as_deref().map(|run| run.output.exit_code),
        Some(Some(0)),
        "the completed workload must be preserved"
    );
    assert!(
        warnings.iter().any(
            |note| matches!(note, RunWarning::Other(message) if message == "cache release failed")
        ),
        "the notes gathered before teardown must survive: {warnings:?}"
    );
    assert_eq!(
        error.exit_code(),
        Some(0),
        "the completed workload status must stay visible"
    );
}

#[test]
fn an_interrupted_successful_cleanup_keeps_the_output() {
    let ledger = ledger();
    let cancellation = Cancellation::never();

    let error: RunError<FakeError> = finish_success(
        &ledger,
        RunCompletion {
            observed: observed(),
            warnings: Vec::new(),
        },
        &cancellation,
        CleanupOutcome::Interrupted,
    )
    .expect_err("an interrupted cleanup must surface");

    let RunError::Cleanup { failure } = &error else {
        panic!("expected a cleanup failure, got {error:?}");
    };
    assert!(failure.interrupted, "an interrupted cleanup must say so");
    assert_eq!(
        failure.output.as_ref().and_then(|output| output.exit_code),
        Some(0),
        "the completed output must be preserved"
    );
    assert_eq!(
        error.exit_code(),
        Some(0),
        "the accessor must still report the completed status"
    );
}

/// A verified cleanup that carries notes still exposes the primary failure.
///
/// The wrapper exists because the run failed, so a source-chain walker must
/// reach the step failure even though cleanup had no typed error of its own.
#[test]
fn a_verified_cleanup_note_exposes_the_primary_failure_as_the_source() {
    let ledger = ledger();
    let cancellation = Cancellation::never();

    let error: RunError<FakeError> = finish_failure(
        &ledger,
        RunFailureInputs {
            primary: RunError::provision(FakeError),
            warnings: vec![RunWarning::Other(String::from("cache release failed"))],
        },
        &cancellation,
        CleanupOutcome::Completed(CleanupReport::default()),
    );

    let RunError::Cleanup { failure } = &error else {
        panic!("expected a cleanup failure, got {error:?}");
    };
    let source = std::error::Error::source(failure.as_ref())
        .expect("the primary failure must remain reachable");
    assert!(
        source.to_string().contains("fake backend failure"),
        "{source}"
    );
}

/// A typed cleanup error stays the first source when both errors exist.
#[test]
fn a_typed_cleanup_error_is_the_source_before_the_primary() {
    let ledger = ledger();
    let cancellation = Cancellation::never();

    let error: RunError<FakeError> = finish_failure(
        &ledger,
        RunFailureInputs {
            primary: RunError::provision(FakeError),
            warnings: Vec::new(),
        },
        &cancellation,
        CleanupOutcome::Failed(cleanup_failure()),
    );

    let RunError::Cleanup { failure } = &error else {
        panic!("expected a cleanup failure, got {error:?}");
    };
    let source = std::error::Error::source(failure.as_ref())
        .expect("the typed cleanup failure must remain reachable");
    assert!(source.to_string().contains("srv-1"), "{source}");
}

/// A signal that arrives during verified cleanup makes a successful run a
/// cancellation while keeping the notes.
#[test]
fn a_signal_during_verified_cleanup_cancels_a_successful_run() {
    let ledger = ledger();
    let (handle, cancellation) = CancelHandle::channel(crate::sync::kill_active_children);
    handle.cancel(Signal::Interrupt);

    let error: RunError<FakeError> = finish_success(
        &ledger,
        RunCompletion {
            observed: observed(),
            warnings: vec![RunWarning::Other(String::from("note"))],
        },
        &cancellation,
        CleanupOutcome::Completed(CleanupReport::default()),
    )
    .expect_err("a signal during cleanup must cancel the run");

    let RunError::Cancelled(cancelled) = error else {
        panic!("expected a cancellation, got {error:?}");
    };
    assert_eq!(cancelled.signal, Signal::Interrupt);
    assert!(cancelled.cleanup.is_none());
    assert_eq!(cancelled.warnings.len(), 1);
}

/// An interrupted cleanup caused by a signal reports the signal and keeps the
/// step failure as primary on the cleanup wrapper.
#[test]
fn a_cancelled_run_with_interrupted_cleanup_keeps_the_signal_and_primary() {
    let ledger = ledger();
    let (handle, cancellation) = CancelHandle::channel(crate::sync::kill_active_children);
    handle.cancel(Signal::Terminate);

    let error: RunError<FakeError> = finish_cancelled(
        &ledger,
        CancelledContext {
            primary: Some(RunError::provision(FakeError)),
            warnings: vec![RunWarning::Other(String::from("note"))],
        },
        &cancellation,
        CleanupOutcome::Interrupted,
    );

    let RunError::Cancelled(cancelled) = error else {
        panic!("expected a cancellation, got {error:?}");
    };
    let cleanup = cancelled.cleanup.as_deref().expect("cleanup interrupted");
    assert!(cleanup.interrupted);
    assert_eq!(cleanup.signal, Some(Signal::Terminate));
    assert!(matches!(
        cleanup.primary.as_deref(),
        Some(RunError::Provision { .. })
    ));
}
