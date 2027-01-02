//! Error classification.
//!
//! These unit tests exercise `src/run/error/mod.rs` and its manifest-safe
//! wording helper. They pin each `RunError` variant's status and manifest
//! message, and verify that sensitive command output, configured paths and
//! teardown notes never leak into the saved record.

use super::{ObservedRun, RunError, sync_problem};
use crate::{
    backend::BackendError,
    provenance::RunStatus,
    sync::{RemoteCommandOutput, SyncError},
};

/// One error with the status and manifest text it must produce.
struct Case {
    error: RunError<BackendError>,
    status: RunStatus,
    fragment: &'static str,
}

#[test]
fn every_error_reports_its_status_and_manifest_message() {
    let mut cases = provisioning_cases();
    cases.extend(sync_and_teardown_cases());
    cases.extend(stop_and_wrapper_cases());
    for case in cases {
        assert_eq!(
            case.error.status(),
            case.status,
            "{case:?}",
            case = case.error
        );
        assert!(
            case.error.manifest_message().contains(case.fragment),
            "{}",
            case.error.manifest_message()
        );
    }
}

/// Provisioning and readiness failures.
fn provisioning_cases() -> Vec<Case> {
    vec![
        Case {
            error: RunError::Provision(BackendError::Validation(String::from("image"))),
            status: RunStatus::Failed,
            fragment: "provisioning",
        },
        Case {
            error: RunError::Wait {
                message: String::from("no address"),
                source: BackendError::Validation(String::from("wait")),
            },
            status: RunStatus::Failed,
            fragment: "ready",
        },
        Case {
            error: RunError::Provisioning {
                message: String::from("cloud-init"),
                source: SyncError::MissingSource {
                    path: camino::Utf8PathBuf::from("/work"),
                },
            },
            status: RunStatus::Failed,
            fragment: "cloud-init",
        },
        Case {
            error: RunError::ProvisioningTimeout {
                message: String::from("late"),
            },
            status: RunStatus::Failed,
            fragment: "timed out",
        },
        Case {
            error: RunError::SshReadiness {
                message: String::from("key rejected"),
                source: crate::readiness::AccessReadinessFailure::new(
                    2,
                    std::time::Duration::from_secs(1),
                    "key rejected",
                ),
            },
            status: RunStatus::Failed,
            fragment: "SSH readiness",
        },
        Case {
            error: RunError::CacheMount {
                message: String::from("transport failed: stderr"),
            },
            status: RunStatus::Failed,
            fragment: "did not complete",
        },
        Case {
            error: RunError::Mount {
                message: String::from("mount start failed"),
                source: SyncError::Spawn {
                    program: String::from("ssh"),
                    message: String::from("missing"),
                },
            },
            status: RunStatus::Failed,
            fragment: "mount",
        },
    ]
}

/// Synchronization and teardown failures.
fn sync_and_teardown_cases() -> Vec<Case> {
    vec![
        Case {
            error: RunError::Sync {
                message: String::from("transfer"),
                source: SyncError::DeadlineExceeded {
                    program: String::from("rsync"),
                    stop_note: String::new(),
                },
            },
            status: RunStatus::Expired,
            fragment: "synchronization",
        },
        Case {
            error: RunError::Remote {
                message: String::from("ssh"),
                source: SyncError::CommandFailure {
                    program: String::from("ssh"),
                    status: Some(3),
                    status_text: String::from("3"),
                    stderr: String::from("secret"),
                },
            },
            status: RunStatus::Failed,
            fragment: "remote command",
        },
        Case {
            error: RunError::Teardown {
                completed: None,
                source: Box::new(BackendError::Validation(String::from("delete"))),
                warnings: Vec::new(),
            },
            status: RunStatus::Failed,
            fragment: "teardown",
        },
        Case {
            error: RunError::Teardown {
                completed: Some(Box::new(ObservedRun {
                    output: RemoteCommandOutput {
                        exit_code: Some(7),
                        stdout: String::new(),
                        stderr: String::new(),
                        wrapper: crate::sync::WrapperOutcome::WorkloadFinished,
                    },
                    pre_stdout: None,
                    post_stdout: None,
                })),
                source: Box::new(BackendError::Validation(String::from("delete failed"))),
                warnings: Vec::new(),
            },
            status: RunStatus::Failed,
            fragment: "teardown",
        },
    ]
}

/// Stops, invalid comparisons and wrapper failures.
fn stop_and_wrapper_cases() -> Vec<Case> {
    vec![
        Case {
            error: RunError::InvalidCompare {
                message: String::from("one arm"),
            },
            status: RunStatus::Failed,
            fragment: "one arm",
        },
        Case {
            error: RunError::Interrupted {
                message: String::from("before sync"),
            },
            status: RunStatus::Interrupted,
            fragment: "before sync",
        },
        Case {
            error: RunError::Expired {
                message: String::from("during sync"),
            },
            status: RunStatus::Expired,
            fragment: "during sync",
        },
        Case {
            error: RunError::WrapperFailed {
                message: String::from("the deadline wrapper could not start"),
            },
            status: RunStatus::Failed,
            fragment: "could not start",
        },
        Case {
            error: RunError::InvalidDestination {
                message: String::from("overlaps the cache mount"),
            },
            status: RunStatus::Failed,
            fragment: "overlaps the cache mount",
        },
        Case {
            error: RunError::DeadlineUnresolved {
                message: String::from("clock unreadable"),
            },
            status: RunStatus::Failed,
            fragment: "request deadline could not be resolved",
        },
    ]
}

#[test]
fn every_sync_error_has_a_manifest_safe_description() {
    let errors = vec![
        SyncError::InvalidConfig {
            field: String::from("remote"),
        },
        SyncError::MissingSource {
            path: camino::Utf8PathBuf::from("/work"),
        },
        SyncError::HomeUnavailable {
            path: String::from("/home/secret/id_ed25519"),
            source: crate::sync::HomeUnavailable,
        },
        SyncError::Spawn {
            program: String::from("ssh"),
            message: String::from("missing"),
        },
        SyncError::DeadlineExceeded {
            program: String::from("ssh"),
            stop_note: String::new(),
        },
        SyncError::DeadlineUnsupported {
            program: String::from("rsync"),
        },
        SyncError::CommandFailure {
            program: String::from("rsync"),
            status: Some(12),
            status_text: String::from("12"),
            stderr: String::from("secret stderr"),
        },
    ];

    for error in errors {
        let description = sync_problem(&error);
        assert!(!description.contains("secret"), "{description}");
    }
}

/// A stop whose teardown also failed must not copy the backend text.
#[test]
fn a_stop_keeps_provider_teardown_text_out_of_the_manifest() {
    for (error, kept) in [
        (
            RunError::<BackendError>::Expired {
                message: String::from("during sync"),
            },
            "during sync",
        ),
        (
            RunError::<BackendError>::Interrupted {
                message: String::from("during sync"),
            },
            "during sync",
        ),
        (
            RunError::<BackendError>::BootstrapTimeout {
                message: String::from("bootstrap budget"),
            },
            "bootstrap budget",
        ),
        (
            RunError::<BackendError>::WrapperFailed {
                message: String::from("wrapper detail"),
            },
            "wrapper detail",
        ),
        (
            RunError::<BackendError>::InvalidCompare {
                message: String::from("arm set"),
            },
            "arm set",
        ),
        (
            RunError::<BackendError>::InvalidDestination {
                message: String::from("destination set"),
            },
            "destination set",
        ),
        (
            RunError::<BackendError>::DeadlineUnresolved {
                message: String::from("deadline set"),
            },
            "request deadline could not be resolved",
        ),
    ] {
        let noted = error.with_teardown_note(Some(&"provider api-key secret-123"));

        let recorded = noted.manifest_message();
        assert!(!recorded.contains("secret-123"), "{recorded}");
        assert!(recorded.contains(kept), "{recorded}");
        // The operator's own diagnostic keeps the detail.
        assert!(noted.to_string().contains("secret-123"), "{noted}");
    }
}

/// A clock whose error text names a credential must not reach a manifest.
#[test]
fn sensitive_clock_text_stays_out_of_the_manifest() {
    let error = RunError::<BackendError>::DeadlineUnresolved {
        message: String::from("clock failed with api-key secret-123"),
    };

    let recorded = error.manifest_message();
    assert_eq!(
        recorded, "request deadline could not be resolved",
        "{recorded}"
    );
    assert!(!recorded.contains("secret-123"), "{recorded}");
    assert!(
        error.to_string().contains("api-key secret-123"),
        "the operator diagnostic keeps the clock's detail: {error}"
    );
}
