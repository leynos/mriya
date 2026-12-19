//! Display tests for every `RunError` variant.
//!
//! A user sees only the outermost `Display` text, so each variant has to say
//! what failed without relying on a cause chain that `write_error` does not
//! print. Keeping the cases together makes a new variant without a test
//! conspicuous.

use std::time::Duration;

use mriya::{
    AccessReadinessFailure,
    ObservedRun,
    RemoteCommandOutput,
    RunError,
    TeardownStage,
    sync::SyncError,
};
use rstest::rstest;
use thiserror::Error;

/// A stand-in backend error, used only to name the generic parameter.
#[derive(Debug, Error)]
enum StubError {
    /// The only failure this stub can represent.
    #[error("stub backend failure")]
    Stub,
}

/// Builds one representative error for every `RunError` variant, paired with
/// the fragment its display must contain.
fn error_cases() -> Vec<(RunError<StubError>, &'static str)> {
    let mut cases = readiness_cases();
    cases.extend(execution_cases());
    cases
}

/// Errors raised while establishing readiness.
fn readiness_cases() -> Vec<(RunError<StubError>, &'static str)> {
    let readiness = AccessReadinessFailure::new(
        2,
        Duration::from_millis(20),
        "SSH authentication as ubuntu@host:22 did not succeed",
    );

    vec![
        (
            RunError::Provision(Box::new(StubError::Stub)),
            "failed to create instance",
        ),
        (
            RunError::Wait {
                message: String::from("not ready"),
                source: Box::new(StubError::Stub),
            },
            "did not become ready",
        ),
        (
            RunError::BootstrapTimeout {
                message: String::from("budget expired"),
            },
            "did not become TCP-ready",
        ),
        (
            RunError::SshReadiness {
                message: String::from("authentication"),
                source: readiness,
            },
            "SSH readiness failed",
        ),
    ]
}

/// Errors raised while doing or tearing down the remote work.
fn execution_cases() -> Vec<(RunError<StubError>, &'static str)> {
    let sync = SyncError::MissingSource {
        path: mriya::sync::Utf8PathBuf::from("/missing"),
    };

    vec![
        (
            RunError::Provisioning {
                message: String::from("provisioning"),
                source: sync.clone(),
            },
            "did not complete",
        ),
        (
            RunError::ProvisioningTimeout {
                message: String::from("timed out"),
            },
            "did not complete",
        ),
        (
            RunError::Sync {
                message: String::from("sync"),
                source: sync.clone(),
            },
            "sync failed",
        ),
        (
            RunError::CacheMount {
                message: String::from("mount"),
                source: None,
            },
            "failed to mount the configured cache volume",
        ),
        (
            RunError::Unmount {
                message: String::from("umount target is busy"),
                source: None,
                stage: None,
                completed: None,
            },
            "may not have been unmounted cleanly",
        ),
        (
            RunError::Remote {
                message: String::from("remote"),
                source: sync,
            },
            "remote command failed",
        ),
        (
            RunError::Teardown {
                completed: None,
                source: StubError::Stub,
                stage: None,
            },
            "failed to destroy instance",
        ),
    ]
}

#[test]
fn every_run_error_explains_itself() {
    for (error, needle) in error_cases() {
        assert!(error.to_string().contains(needle), "{error}");
    }
}

/// Builds a completed run with the supplied remote status.
fn observed_run(exit_code: Option<i32>) -> ObservedRun {
    ObservedRun {
        output: RemoteCommandOutput {
            exit_code,
            stdout: String::new(),
            stderr: String::new(),
        },
        pre_stdout: None,
        post_stdout: None,
    }
}

#[test]
fn teardown_failure_keeps_the_remote_status_visible() {
    let error = RunError::Teardown {
        completed: Some(Box::new(observed_run(Some(7)))),
        source: StubError::Stub,
        stage: None,
    };

    assert_eq!(error.exit_code(), Some(7), "the status must be accessible");
    assert!(
        error
            .to_string()
            .contains("(remote command exited with status 7)"),
        "the display must report the preserved status: {error}"
    );
}

#[test]
fn teardown_failure_reports_a_missing_remote_status() {
    let error: RunError<StubError> = RunError::Teardown {
        completed: Some(Box::new(observed_run(None))),
        source: StubError::Stub,
        stage: None,
    };

    assert_eq!(
        error.exit_code(),
        None,
        "a workload without a status reports none"
    );
    assert!(
        error
            .to_string()
            .contains("(remote command terminated without an exit status)"),
        "the display must use the missing-status wording: {error}"
    );
}

#[rstest]
#[case::teardown(
    RunError::Teardown {
        completed: Some(Box::new(observed_run(Some(7)))),
        source: StubError::Stub,
        stage: None,
    },
    "failed to destroy instance: stub backend failure (remote command exited with status 7)",
)]
#[case::unmount(
    RunError::Unmount {
        message: String::from("umount target is busy"),
        source: None,
        stage: None,
        completed: Some(Box::new(observed_run(Some(7)))),
    },
    "the cache may not have been unmounted cleanly: umount target is busy (remote command exited with status 7)",
)]
fn constructible_errors_render_their_contract(
    #[case] error: RunError<StubError>,
    #[case] expected: &str,
) {
    assert_eq!(
        error.to_string(),
        expected,
        "the display must name its own failure without borrowing another prefix"
    );
}

#[test]
fn teardown_failure_without_a_completed_run_adds_no_status_suffix() {
    let error: RunError<StubError> = RunError::Teardown {
        completed: None,
        source: StubError::Stub,
        stage: None,
    };

    assert!(
        error.completed_run().is_none(),
        "a split-lifecycle teardown carries no workload"
    );
    assert_eq!(
        error.to_string(),
        "failed to destroy instance: stub backend failure",
        "a split-lifecycle teardown has no workload status to report"
    );
}

/// A cleanup failure names the provider stage that also failed.
#[rstest]
#[case::teardown(RunError::Teardown {
    completed: None,
    source: StubError::Stub,
    stage: Some(TeardownStage::Detaching),
})]
#[case::unmount(RunError::Unmount {
    message: String::from("umount target is busy"),
    source: Some(Box::new(StubError::Stub)),
    stage: Some(TeardownStage::Detaching),
    completed: None,
})]
fn cleanup_failure_names_the_failed_stage(#[case] error: RunError<StubError>) {
    let rendered = error.to_string();
    assert!(
        rendered.contains(TeardownStage::Detaching.as_str()),
        "the display must name the failed teardown stage: {rendered}"
    );
}

/// An unmount failure after completed work keeps both cleanup outcomes.
#[test]
fn unmount_failure_keeps_the_provider_source_and_completed_run() {
    let error: RunError<StubError> = RunError::Unmount {
        message: String::from("umount target is busy"),
        source: Some(Box::new(StubError::Stub)),
        stage: None,
        completed: Some(Box::new(observed_run(Some(7)))),
    };

    assert_eq!(error.exit_code(), Some(7), "the remote status must survive");
    assert!(
        error.completed_run().is_some(),
        "the completed workload must be inspectable"
    );
    let source =
        std::error::Error::source(&error).expect("the provider failure must remain a source");
    assert!(
        source.to_string().contains("stub backend failure"),
        "the provider failure must be preserved: {source}"
    );
    assert!(
        error
            .to_string()
            .contains("may not have been unmounted cleanly"),
        "the display must still name the unmount failure: {error}"
    );
}

/// An unmount failure with no provider error and no completed workload.
#[test]
fn unmount_failure_without_cleanup_context_reports_no_status() {
    let error: RunError<StubError> = RunError::Unmount {
        message: String::from("umount target is busy"),
        source: None,
        stage: None,
        completed: None,
    };

    assert_eq!(
        error.exit_code(),
        None,
        "no completed workload means no remote status"
    );
    assert!(
        error.completed_run().is_none(),
        "no completed workload was recorded"
    );
    assert!(
        std::error::Error::source(&error).is_none(),
        "no provider failure was recorded"
    );
}
