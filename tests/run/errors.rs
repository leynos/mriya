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
    RunWarning,
    presentation::run::render_run_error,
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
            RunError::Provision(StubError::Stub),
            "failed to create instance",
        ),
        (
            RunError::Wait {
                message: String::from("not ready"),
                source: StubError::Stub,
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
            RunError::Mount {
                message: String::from("spawn"),
                source: sync.clone(),
            },
            "cache volume mount failed",
        ),
        (
            RunError::CacheMount {
                message: String::from("mount"),
            },
            "cache volume mount failed",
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
                source: Box::new(StubError::Stub),
                warnings: Vec::new(),
            },
            "failed to destroy instance",
        ),
    ]
}

/// Comparison, stop and destination errors raised around execution.
fn comparison_and_stop_cases() -> Vec<(RunError<StubError>, &'static str)> {
    vec![
        (
            RunError::InvalidCompare {
                message: String::from("arm set"),
            },
            "invalid comparison",
        ),
        (
            RunError::InvalidDestination {
                message: String::from("destination"),
            },
            "invalid destination",
        ),
        (
            RunError::DeadlineUnresolved {
                message: String::from("clock"),
            },
            "deadline could not be resolved",
        ),
        (
            RunError::Interrupted {
                message: String::from("stop"),
            },
            "run interrupted",
        ),
        (
            RunError::Expired {
                message: String::from("lifetime"),
            },
            "run lifetime expired",
        ),
        (
            RunError::WrapperFailed {
                message: String::from("wrapper"),
            },
            "deadline wrapper failed",
        ),
    ]
}

#[test]
fn every_run_error_explains_itself() {
    for (error, needle) in error_cases().into_iter().chain(comparison_and_stop_cases()) {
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
            wrapper: mriya::sync::WrapperOutcome::WorkloadFinished,
        },
        pre_stdout: None,
        post_stdout: None,
    }
}

#[test]
fn teardown_failure_keeps_the_remote_status_visible() {
    let error: RunError<StubError> = RunError::Teardown {
        completed: Some(Box::new(observed_run(Some(7)))),
        source: Box::new(StubError::Stub),
        warnings: Vec::new(),
    };

    assert_eq!(error.exit_code(), Some(7), "the status must be accessible");
    assert!(
        render_run_error(&error).contains("(remote command exited with status 7)"),
        "the rendered failure must report the preserved status: {}",
        render_run_error(&error)
    );
}

#[test]
fn teardown_failure_reports_a_missing_remote_status() {
    let error: RunError<StubError> = RunError::Teardown {
        completed: Some(Box::new(observed_run(None))),
        source: Box::new(StubError::Stub),
        warnings: Vec::new(),
    };

    assert_eq!(error.exit_code(), None);
    assert!(
        render_run_error(&error).contains("(remote command terminated without an exit status)"),
        "the rendered failure must use the missing-status wording: {}",
        render_run_error(&error)
    );
}

#[rstest]
#[case::mount(
    RunError::Mount {
        message: String::from("failed to spawn ssh: denied"),
        source: SyncError::Spawn {
            program: String::from("ssh"),
            message: String::from("denied"),
        },
    },
    "cache volume mount failed: failed to spawn ssh: denied",
)]
#[case::teardown(
    RunError::Teardown {
        completed: Some(Box::new(observed_run(Some(7)))),
        source: Box::new(StubError::Stub),
        warnings: Vec::new(),
    },
    "failed to destroy instance: stub backend failure",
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
        source: Box::new(StubError::Stub),
        warnings: Vec::new(),
    };

    assert!(error.completed_run().is_none());
    assert_eq!(
        error.to_string(),
        "failed to destroy instance: stub backend failure",
        "a split-lifecycle teardown has no workload status to report"
    );
}

#[test]
fn teardown_failure_rendering_preserves_the_gathered_warnings() {
    let error: RunError<StubError> = RunError::Teardown {
        completed: None,
        source: Box::new(StubError::Stub),
        warnings: vec![RunWarning::Other(String::from(
            "cache volume stayed mounted",
        ))],
    };

    let rendered = render_run_error(&error);
    assert!(
        rendered.contains("; note: cache volume stayed mounted"),
        "the rendered failure must keep the pre-teardown notes: {rendered}"
    );
    assert_eq!(
        error.to_string(),
        "failed to destroy instance: stub backend failure",
        "the domain display must carry only the failure facts"
    );
}
