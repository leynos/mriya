//! Unit tests for controlled outcome composition.

use super::*;
use crate::{
    cleanup::{CleanupFailure, CleanupReport},
    ownership::{AllocationScope, ResourceLedger, ResourceRef},
    run::{RunCleanupFailure, RunError, RunWarning},
    run_control::StopReason,
    sync::RemoteCommandOutput,
};

/// Provider failure used to name the backend-error type parameter.
#[derive(Debug, thiserror::Error)]
#[error("fake backend failure")]
struct FakeError;

/// Builds an empty in-memory ledger.
fn ledger() -> ResourceLedger { ResourceLedger::in_memory(AllocationScope::new("zone", "project")) }

/// Builds a completed workload observed for the outcome.
fn observed(status: i32) -> ObservedRun {
    ObservedRun {
        output: RemoteCommandOutput {
            exit_code: Some(status),
            stdout: String::from("out"),
            stderr: String::new(),
        },
        pre_stdout: None,
        post_stdout: None,
    }
}

/// Builds a teardown failure naming one residual resource.
fn cleanup_failure() -> CleanupFailure {
    let mut failure = CleanupFailure::new();
    failure.add(ResourceRef::server("srv-1", "zone"), "denied");
    failure
}

/// A verified cleanup with no stop reason returns the observed run and notes.
#[test]
fn a_completed_controlled_run_keeps_its_notes() {
    let ledger = ledger();
    let report = CleanupReport {
        removed: vec![ResourceRef::server("srv-1", "zone")],
        preserved: vec![ResourceRef::instance_volume("vol-1", "zone")],
        warnings: vec![String::from("cache release deferred")],
    };

    let (observed, warnings) = compose_controlled_success::<FakeError>(ControlledSuccess {
        ledger: &ledger,
        observed: observed(0),
        warnings: vec![RunWarning::Other(String::from("before teardown"))],
        report: Some(report),
        stop_reason: None,
    })
    .expect("verified cleanup completes the run");

    assert_eq!(observed.output.exit_code, Some(0));
    assert!(
        warnings.iter().any(|warning| matches!(
            warning,
            RunWarning::Other(message) if message == "before teardown"
        )),
        "{warnings:?}"
    );
    assert!(
        warnings.iter().any(|warning| matches!(
            warning,
            RunWarning::Cleanup(message) if message == "cache release deferred"
        )),
        "{warnings:?}"
    );
    assert!(
        warnings
            .iter()
            .any(|warning| matches!(warning, RunWarning::Preserved { .. })),
        "{warnings:?}"
    );
}

/// A missing cleanup report still composes a completed run.
#[test]
fn a_missing_cleanup_report_completes_without_notes() {
    let ledger = ledger();

    let (observed, warnings) = compose_controlled_success::<FakeError>(ControlledSuccess {
        ledger: &ledger,
        observed: observed(3),
        warnings: Vec::new(),
        report: None,
        stop_reason: None,
    })
    .expect("a missing report composes as verified cleanup");

    assert_eq!(observed.output.exit_code, Some(3));
    assert!(warnings.is_empty(), "{warnings:?}");
}

/// A stop recorded during teardown keeps the first status and verified cleanup.
#[test]
fn a_stop_during_verified_teardown_keeps_the_stop_status() {
    let ledger = ledger();

    let error = compose_controlled_success::<FakeError>(ControlledSuccess {
        ledger: &ledger,
        observed: observed(0),
        warnings: vec![RunWarning::Other(String::from("before teardown"))],
        report: Some(CleanupReport::default()),
        stop_reason: Some(StopReason::Terminated),
    })
    .expect_err("a stop during teardown must not complete the run");

    let RunError::Cleanup { failure } = error else {
        panic!("expected a cleanup wrapper, got {error:?}");
    };
    assert!(failure.cleanup_verified, "{failure:?}");
    assert!(failure.cleanup.is_none(), "{failure:?}");
    assert_eq!(failure.signal, None);
    assert_eq!(
        failure.output.as_ref().and_then(|output| output.exit_code),
        Some(0)
    );
    assert!(matches!(
        failure.primary.as_deref(),
        Some(RunError::Stopped {
            reason: StopReason::Terminated,
            ..
        })
    ));
    assert!(
        failure.warnings.iter().any(
            |warning| matches!(warning, RunWarning::Other(message) if message == "before teardown")
        ),
        "{:?}",
        failure.warnings
    );
}

/// A teardown failure after work completed is reported with the observed run.
#[test]
fn a_teardown_failure_keeps_the_completed_workload() {
    let ledger = ledger();

    let error = compose_controlled_teardown_failure::<FakeError>(ControlledTeardownFailure {
        ledger: &ledger,
        error: RunTeardownError::Failed(cleanup_failure()),
        completed: Some(observed(7)),
        warnings: vec![RunWarning::Other(String::from("before teardown"))],
        stop_reason: None,
    });

    let RunError::Teardown {
        completed,
        warnings,
        ..
    } = error
    else {
        panic!("expected a teardown failure, got {error:?}");
    };
    assert_eq!(
        completed.as_deref().map(|run| run.output.exit_code),
        Some(Some(7))
    );
    assert_eq!(warnings.len(), 1);
    let warning = warnings.first().expect("one warning is recorded");
    assert!(warning.to_string().contains("before teardown"));
}

/// A stop during a failed teardown keeps the stop reason beside the residue.
#[test]
fn a_stop_during_a_failed_teardown_keeps_the_stop_status() {
    let ledger = ledger();

    let error = compose_controlled_teardown_failure::<FakeError>(ControlledTeardownFailure {
        ledger: &ledger,
        error: RunTeardownError::Failed(cleanup_failure()),
        completed: None,
        warnings: Vec::new(),
        stop_reason: Some(StopReason::TimedOut),
    });

    let RunError::Cleanup { failure } = error else {
        panic!("expected a cleanup wrapper, got {error:?}");
    };
    assert!(!failure.cleanup_verified);
    assert!(failure.cleanup.is_some());
    assert!(failure.output.is_none());
    assert!(matches!(
        failure.primary.as_deref(),
        Some(RunError::Stopped {
            reason: StopReason::TimedOut,
            ..
        })
    ));
}

/// An interrupted teardown wraps the fallback stop reason when none was recorded.
#[test]
fn an_interrupted_teardown_without_a_stop_reason_uses_sigint() {
    let ledger = ledger();

    let error = compose_controlled_teardown_failure::<FakeError>(ControlledTeardownFailure {
        ledger: &ledger,
        error: RunTeardownError::Interrupted,
        completed: Some(observed(0)),
        warnings: Vec::new(),
        stop_reason: None,
    });

    let RunError::Cleanup { failure } = error else {
        panic!("expected a cleanup wrapper, got {error:?}");
    };
    assert!(!failure.cleanup_verified);
    assert!(failure.cleanup.is_none());
    assert_eq!(
        failure.output.as_ref().and_then(|output| output.exit_code),
        Some(0)
    );
    assert!(matches!(
        failure.primary.as_deref(),
        Some(RunError::Stopped {
            reason: StopReason::Interrupted,
            ..
        })
    ));
}

/// An interrupted teardown keeps the first recorded stop reason when present.
#[test]
fn an_interrupted_teardown_keeps_the_first_stop_reason() {
    let ledger = ledger();

    let error = compose_controlled_teardown_failure::<FakeError>(ControlledTeardownFailure {
        ledger: &ledger,
        error: RunTeardownError::Interrupted,
        completed: None,
        warnings: Vec::new(),
        stop_reason: Some(StopReason::Terminated),
    });

    let RunError::Cleanup { failure } = error else {
        panic!("expected a cleanup wrapper, got {error:?}");
    };
    assert!(matches!(
        failure.primary.as_deref(),
        Some(RunError::Stopped {
            reason: StopReason::Terminated,
            ..
        })
    ));
}

/// A stop recorded during teardown after a work failure replaces the primary
/// status but keeps the earlier failure as a visible warning.
#[test]
fn a_late_stop_after_a_work_failure_keeps_the_stop_status_and_warning() {
    let primary = RunError::<FakeError>::CacheMount {
        message: String::from("step failed before signal"),
    };

    let error = stop_primary(primary, Some(StopReason::Terminated));

    let RunError::Cleanup { failure } = error else {
        panic!("expected a cleanup wrapper, got {error:?}");
    };
    assert_eq!(
        failure.primary.as_deref().and_then(RunError::stop_reason),
        Some(StopReason::Terminated)
    );
    assert!(
        failure
            .warnings
            .iter()
            .any(|warning| warning.to_string().contains("step failed before signal")),
        "{:?}",
        failure.warnings
    );
}

/// A late SIGINT after a verified cleanup wrapper preserves the wrapper's
/// verified flag and replaces the primary with the stop.
#[test]
fn a_late_sigint_preserves_the_cleanup_wrapper_and_stop_status() {
    let primary = RunError::<FakeError>::Cleanup {
        failure: Box::new(RunCleanupFailure {
            primary: Some(Box::new(RunError::CacheMount {
                message: String::from("cleanup detail"),
            })),
            output: None,
            cleanup: None,
            cleanup_verified: true,
            recovery: None,
            interrupted: false,
            signal: None,
            warnings: Vec::new(),
        }),
    };

    let error = stop_primary(primary, Some(StopReason::Interrupted));

    let RunError::Cleanup { failure } = error else {
        panic!("expected a cleanup wrapper, got {error:?}");
    };
    assert!(failure.cleanup_verified, "{failure:?}");
    assert_eq!(
        failure.primary.as_deref().and_then(RunError::stop_reason),
        Some(StopReason::Interrupted)
    );
    assert!(!failure.warnings.is_empty(), "{:?}", failure.warnings);
}

/// An existing stop reason is never overwritten by a later one.
#[test]
fn an_existing_stop_is_not_overwritten_by_a_late_stop() {
    let primary = RunError::<FakeError>::Stopped {
        reason: StopReason::TimedOut,
        message: String::from("run timed out"),
    };

    let error = stop_primary(primary, Some(StopReason::Terminated));

    assert_eq!(
        error.stop_reason(),
        Some(StopReason::TimedOut),
        "the first stop reason must win"
    );
}
