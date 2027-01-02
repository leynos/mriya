//! Unit tests for composing outcomes around a recorded cleanup outcome.
//!
//! The provisioned scope runs cleanup exactly once, so these tests pass the
//! outcome it recorded rather than driving a backend themselves. The cleanup
//! invocation itself is covered by the orchestrator's behavioural scenarios.

mod journal;

use super::*;
use crate::{
    cancel::CancelHandle,
    cleanup::{CleanupFailure, CleanupReport},
    ownership::ResourceRef,
    sync::RemoteCommandOutput,
};

/// Provider failure used to name the generic parameter.
#[derive(Debug, thiserror::Error)]
#[error("fake backend failure")]
pub(super) struct FakeError;

/// The residue the fake reports when cleanup fails.
fn cleanup_failure() -> CleanupFailure {
    let mut failure = CleanupFailure::new();
    failure.add(ResourceRef::server("srv-1", "zone"), "denied");
    failure
}

pub(super) fn ledger() -> ResourceLedger {
    ResourceLedger::in_memory(crate::ownership::AllocationScope::new("zone", "project"))
}

/// A completed run for composition tests.
pub(super) fn observed() -> ObservedRun {
    ObservedRun {
        output: RemoteCommandOutput {
            exit_code: Some(0),
            stdout: String::new(),
            stderr: String::new(),
            stdout_truncated: false,
            stderr_truncated: false,
        },
        pre_stdout: None,
        pre_stdout_truncated: false,
        post_stdout: None,
        post_stdout_truncated: false,
    }
}

#[test]
fn a_failure_with_verified_cleanup_keeps_the_primary_error() {
    let ledger = ledger();
    let cancellation = Cancellation::never();

    let error: RunError<FakeError> = finish_failure(
        &ledger,
        RunFailureInputs {
            primary: RunError::Provision(FakeError),
            warnings: Vec::new(),
        },
        &cancellation,
        CleanupOutcome::Completed(CleanupReport::default()),
    );

    assert!(matches!(error, RunError::Provision(FakeError)), "{error:?}");
}

#[test]
fn a_failure_with_residue_reports_the_cleanup_failure() {
    let ledger = ledger();
    let cancellation = Cancellation::never();

    let error: RunError<FakeError> = finish_failure(
        &ledger,
        RunFailureInputs {
            primary: RunError::Provision(FakeError),
            warnings: vec![RunWarning::Other(String::from("cache release failed"))],
        },
        &cancellation,
        CleanupOutcome::Failed(cleanup_failure()),
    );

    let RunError::Cleanup { failure } = error else {
        panic!("expected a cleanup failure, got {error:?}");
    };
    let rendered = failure.to_string();
    assert!(rendered.contains("srv-1"), "{rendered}");
    assert!(rendered.contains("cache release failed"), "{rendered}");
    assert!(
        rendered.contains("after: failed to create instance"),
        "{rendered}"
    );
}

#[test]
fn a_failure_with_interrupted_cleanup_reports_the_interruption() {
    let ledger = ledger();
    let cancellation = Cancellation::never();

    let error: RunError<FakeError> = finish_failure(
        &ledger,
        RunFailureInputs {
            primary: RunError::Provision(FakeError),
            warnings: Vec::new(),
        },
        &cancellation,
        CleanupOutcome::Interrupted,
    );

    let RunError::Cleanup { failure } = error else {
        panic!("expected a cleanup failure, got {error:?}");
    };
    assert!(
        failure.interrupted,
        "the outcome must be marked interrupted"
    );
    assert!(failure.to_string().contains("second signal"), "{failure}");
}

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
            primary: Some(RunError::Provision(FakeError)),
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
            primary: Some(RunError::Provision(FakeError)),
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
            primary: RunError::Provision(FakeError),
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
            primary: RunError::Provision(FakeError),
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
