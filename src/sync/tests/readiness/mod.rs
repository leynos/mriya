//! Tests for the authenticated SSH readiness gate.
//!
//! The gate is exercised against the production `Syncer` and the shared
//! scripted runner, so the assertions describe the real argument list, retry
//! order and diagnostics rather than a fake gate's idea of them.

mod deadline;
mod retries;

use std::time::Duration;

use super::super::*;
use crate::test_support::ScriptedRunner;

/// A short policy keeps a timeout scenario fast while still retrying.
const SHORT_POLICY: SshReadinessPolicy =
    SshReadinessPolicy::new(Duration::from_millis(1), Duration::from_millis(100));

/// Builds a syncer over `runner` with `config`.
///
/// Configuration validation is fallible, so the helper propagates the error
/// rather than panicking: each calling test body unwraps, where a failure is
/// that test's verdict and carries its own line.
fn syncer(
    config: SyncConfig,
    runner: &ScriptedRunner,
) -> Result<Syncer<ScriptedRunner>, SyncError> {
    Syncer::new(config, runner.clone())
}

/// Builds a timeout with a fixed last probe and clean warning.
fn timeout_with(
    kind: crate::sync::ProbeFailureKind,
    last_probe: &str,
    last_stderr_line: &str,
) -> SshReadinessTimeout {
    SshReadinessTimeout {
        user: String::from("ubuntu"),
        host: String::from("203.0.113.7"),
        port: 22,
        identity: String::from("/home/tester/.ssh/id_ed25519"),
        timeout: Duration::from_secs(300),
        elapsed: Duration::from_secs(300),
        attempts: 60,
        last_probe: String::from(last_probe),
        last_stderr_line: String::from(last_stderr_line),
        kind,
        cleanup_warning: String::new(),
    }
}

/// A publickey denial is classified as an authentication refusal.
#[test]
fn a_publickey_denial_is_classified_as_permission_denied() {
    assert_eq!(
        crate::sync::classify_probe(
            Some(255),
            "Warning: Permanently added\nPermission denied (publickey).\n"
        ),
        crate::sync::ProbeFailureKind::PermissionDenied
    );
}

/// Another exit 255 is classified as a connection failure.
#[test]
fn another_exit_255_is_classified_as_a_connection_failure() {
    assert_eq!(
        crate::sync::classify_probe(
            Some(255),
            "ssh: connect to host 203.0.113.7 port 22: Connection refused\n"
        ),
        crate::sync::ProbeFailureKind::Connection
    );
}

/// A non-255 status is classified as other.
#[test]
fn a_non_255_status_is_classified_as_other() {
    assert_eq!(
        crate::sync::classify_probe(Some(1), "remote command failed\n"),
        crate::sync::ProbeFailureKind::Other
    );
}

/// The rendered timeout carries the user, host, last stderr line, guidance
/// and the restricted-API-key note.
#[test]
fn the_rendered_timeout_is_actionable() {
    let rendered = timeout_with(
        crate::sync::ProbeFailureKind::PermissionDenied,
        "exit status 255: Permission denied (publickey).",
        "Permission denied (publickey).",
    )
    .to_string();

    for expected in [
        "ubuntu@203.0.113.7:22",
        "/home/tester/.ssh/id_ed25519",
        "Permission denied (publickey).",
        "private key is available locally",
        "MRIYA_SYNC_SSH_ACCESS=ephemeral",
        "ssh_user",
        "restricted API key cannot list or add project keys",
    ] {
        assert!(
            rendered.contains(expected),
            "missing `{expected}`: {rendered}"
        );
    }
}
