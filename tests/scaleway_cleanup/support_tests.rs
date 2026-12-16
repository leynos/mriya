//! Unit tests for the live suite's outcome classification.
//!
//! These cases pin the rules that decide whether a live failure skips or
//! fails. A cleanup-bearing failure must never skip, because the scenario ran
//! and left residue; hiding that behind a permission skip would report a leak
//! as clean.

use mriya::{CleanupFailure, RunCleanupFailure, RunError, ScalewayBackendError};

use super::support::{LiveOutcome, LiveRunResult, run_permission_reason, with_cleanup};

/// A cleanup failure whose rendered primary reports a permission denial.
fn permission_cleanup_failure() -> RunError<ScalewayBackendError> {
    RunError::Cleanup {
        failure: Box::new(RunCleanupFailure {
            primary: Some(Box::new(RunError::Provision(
                ScalewayBackendError::AccessDenied {
                    operation: String::from("create server"),
                    status: 403,
                    message: String::from("permissions_denied"),
                },
            ))),
            output: None,
            cleanup: Some(CleanupFailure::new()),
            cleanup_verified: false,
            recovery: None,
            interrupted: false,
            signal: None,
            warnings: Vec::new(),
        }),
    }
}

/// A permission-denied failure that did not run cleanup.
fn permission_only_failure() -> RunError<ScalewayBackendError> {
    RunError::Provision(ScalewayBackendError::AccessDenied {
        operation: String::from("create server"),
        status: 403,
        message: String::from("permissions_denied"),
    })
}

#[test]
fn a_permission_denial_without_cleanup_skips() {
    let result: LiveRunResult = Err(permission_only_failure());

    assert!(
        matches!(run_permission_reason(&result), Some(LiveOutcome::Skip(_))),
        "a permission-only failure must skip"
    );
}

#[test]
fn a_cleanup_failure_is_never_a_permission_skip() {
    let result: LiveRunResult = Err(permission_cleanup_failure());

    assert!(
        run_permission_reason(&result).is_none(),
        "a cleanup-bearing failure must go on to be reported, not skipped"
    );
}

#[test]
fn a_failed_cleanup_outranks_a_create_skip() {
    let cleanup = Err(LiveOutcome::Failed(String::from("cleanup left residue")));
    let create = Err(LiveOutcome::Skip(String::from("permissions denied")));

    match with_cleanup(cleanup, create) {
        Err(LiveOutcome::Failed(cause)) => {
            assert!(cause.contains("cleanup left residue"), "{cause}");
            assert!(cause.contains("permissions denied"), "{cause}");
        }
        Ok(()) => panic!("a cleanup failure must win over a create skip"),
        Err(LiveOutcome::Passed | LiveOutcome::Skip(_)) => {
            panic!("a cleanup failure must win over a create skip")
        }
    }
}

#[test]
fn a_successful_cleanup_preserves_the_create_outcome() {
    assert!(
        with_cleanup(Ok(()), Ok(())).is_ok(),
        "a clean scenario passes"
    );
    assert!(
        matches!(
            with_cleanup(Ok(()), Err(LiveOutcome::Skip(String::from("skip")))),
            Err(LiveOutcome::Skip(_))
        ),
        "a permission-only skip survives a successful cleanup"
    );
}
