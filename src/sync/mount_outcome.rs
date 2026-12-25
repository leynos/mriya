//! Classification of a completed cache-mount SSH call.
//!
//! The SSH client reserves exit status 255 for its own failures. The remote
//! mount payload rewrites a remote 255 to 1, so a 255 or an absent status on
//! the completed call means SSH itself failed and the mount's state is
//! unknown. Every other non-zero status belongs to the mount command and is
//! tolerated. This module is the only place that rule is applied; the run
//! layer consumes the typed result and never sees a raw status.

use std::fmt;

use super::RemoteCommandOutput;

/// Exit status the SSH client reserves for its own failures.
const SSH_TRANSPORT_FAILURE: i32 = 255;

/// What a completed cache-mount call settled.
#[derive(Debug)]
pub(crate) enum CacheMountOutcome {
    /// The volume is mounted, including when it already was.
    Mounted,
    /// The mount failed, which a run tolerates.
    TolerableFailure {
        /// Status reported by the remote mount.
        status: i32,
        /// Trimmed stderr reported by the remote mount.
        stderr: String,
    },
    /// SSH itself failed, so the remote mount's result is unknown.
    TransportFailure(CacheMountTransportFailure),
}

/// The SSH failure that left a cache mount's state unknown.
#[derive(Debug)]
pub(crate) struct CacheMountTransportFailure {
    /// Remote user the SSH call authenticated as.
    pub(crate) user: String,
    /// Host the SSH call targeted.
    pub(crate) host: String,
    /// Port the SSH call targeted.
    pub(crate) port: u16,
    /// Exit status reported by SSH: 255, or none when it had no status.
    pub(crate) status: Option<i32>,
    /// Trimmed stderr from the SSH call.
    pub(crate) stderr: String,
}

impl fmt::Display for CacheMountTransportFailure {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let status_text = self.status.map_or_else(
            || String::from("no exit status"),
            |code| format!("status {code}"),
        );
        let stderr_text = if self.stderr.is_empty() {
            "no stderr"
        } else {
            self.stderr.as_str()
        };
        write!(
            formatter,
            "SSH failed while mounting the cache volume as {user}@{host}:{port} \
             ({status_text}): {stderr_text}",
            user = self.user,
            host = self.host,
            port = self.port,
        )
    }
}

impl CacheMountOutcome {
    /// Classifies a completed mount call against the SSH status contract.
    ///
    /// For example, status 0 is a mount, status 32 is a tolerated mount
    /// failure, and status 255 or no status is a transport failure carrying
    /// the SSH identity for the diagnostic.
    pub(crate) fn classify(
        output: &RemoteCommandOutput,
        user: &str,
        host: &str,
        port: u16,
    ) -> Self {
        let stderr = output.stderr.trim().to_owned();
        match output.exit_code {
            Some(0) => Self::Mounted,
            Some(status) if status != SSH_TRANSPORT_FAILURE => {
                Self::TolerableFailure { status, stderr }
            }
            status => Self::TransportFailure(CacheMountTransportFailure {
                user: user.to_owned(),
                host: host.to_owned(),
                port,
                status,
                stderr,
            }),
        }
    }
}

#[cfg(test)]
mod tests {
    //! Classification cases for the SSH status contract.

    use rstest::rstest;

    use super::*;

    /// The classification a case expects.
    enum Expected {
        Mounted,
        Tolerated(i32),
        Transport(Option<i32>),
    }

    /// A completed call is judged by its status, not by how it was produced.
    #[rstest]
    #[case::mounted(Some(0), Expected::Mounted)]
    #[case::tolerated(Some(32), Expected::Tolerated(32))]
    #[case::ssh_reserved(Some(255), Expected::Transport(Some(255)))]
    #[case::no_status(None, Expected::Transport(None))]
    fn classifies_a_completed_mount(#[case] exit_code: Option<i32>, #[case] expected: Expected) {
        let output = RemoteCommandOutput {
            exit_code,
            stdout: String::new(),
            stderr: String::from("boom\n"),
            stdout_truncated: false,
            stderr_truncated: false,
        };

        let outcome = CacheMountOutcome::classify(&output, "ubuntu", "203.0.113.7", 2222);

        match (outcome, expected) {
            (CacheMountOutcome::Mounted, Expected::Mounted) => {}
            (
                CacheMountOutcome::TolerableFailure { status, stderr },
                Expected::Tolerated(expected_status),
            ) => {
                assert_eq!(status, expected_status);
                assert_eq!(stderr, "boom");
            }
            (
                CacheMountOutcome::TransportFailure(failure),
                Expected::Transport(expected_status),
            ) => {
                assert_eq!(failure.user, "ubuntu");
                assert_eq!(failure.host, "203.0.113.7");
                assert_eq!(failure.port, 2222);
                assert_eq!(failure.status, expected_status);
                assert_eq!(failure.stderr, "boom");
            }
            (other, _) => panic!("unexpected classification: {other:?}"),
        }
    }

    /// The transport diagnostic names the SSH identity and the failure.
    #[test]
    fn the_transport_failure_explains_itself() {
        let failure = CacheMountTransportFailure {
            user: String::from("ubuntu"),
            host: String::from("203.0.113.7"),
            port: 2222,
            status: Some(255),
            stderr: String::from("connection reset"),
        };

        let rendered = failure.to_string();

        for expected in ["ubuntu@203.0.113.7:2222", "status 255", "connection reset"] {
            assert!(
                rendered.contains(expected),
                "the diagnostic must contain '{expected}': {rendered}"
            );
        }
    }
}
