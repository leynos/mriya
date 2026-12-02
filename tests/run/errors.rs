//! Display tests for every `RunError` variant.
//!
//! A user sees only the outermost `Display` text, so each variant has to say
//! what failed without relying on a cause chain that `write_error` does not
//! print. Keeping the cases together makes a new variant without a test
//! conspicuous.

use std::time::Duration;

use mriya::{RunError, SshReadinessFailure, sync::SyncError};
use thiserror::Error;

/// A stand-in backend error, used only to name the generic parameter.
#[derive(Debug, Error)]
enum StubError {
    /// The only failure this stub can represent.
    #[error("stub backend failure")]
    Stub,
}

/// Builds the typed SSH failure that left a cache mount's state unknown.
fn mount_transport_failure() -> mriya::sync::CacheMountTransportFailure {
    mriya::sync::CacheMountTransportFailure {
        user: String::from("ubuntu"),
        host: String::from("203.0.113.7"),
        port: 22,
        status: Some(255),
        stderr: String::from("connection reset"),
    }
}

/// Builds one representative error for every `RunError` variant, paired with
/// the fragment its display must contain.
fn error_cases() -> Vec<(RunError<StubError>, &'static str)> {
    let sync = SyncError::MissingSource {
        path: mriya::sync::Utf8PathBuf::from("/missing"),
    };
    let readiness = SshReadinessFailure::new(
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
            RunError::SshReadiness {
                message: String::from("authentication"),
                source: readiness,
            },
            "SSH readiness failed",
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
                source: mount_transport_failure(),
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
            RunError::Teardown(StubError::Stub),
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
