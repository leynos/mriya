//! Adapter diagnostics for the authenticated readiness gate.
//!
//! The gate reports what it tried in [`SshReadinessTimeout`], and a probe that
//! could not start is reported as [`SshReadinessError::Command`] with the
//! retry state it had reached. [`AccessReadinessFailure`] is the domain value
//! these translate into.

use std::{fmt, time::Duration};

use thiserror::Error;

use super::super::{RemoteCommandOutput, SyncError};
use crate::readiness::AccessReadinessFailure;

/// Why a completed SSH probe did not authenticate.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ProbeFailureKind {
    /// The server refused the offered key (`Permission denied (publickey`).
    PermissionDenied,
    /// `ssh` exited 255 without a publickey denial, such as a refused
    /// connection or a transport timeout.
    Connection,
    /// Another exit status, or no exit status at all.
    Other,
}

impl fmt::Display for ProbeFailureKind {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::PermissionDenied => "the SSH server refused the key",
            Self::Connection => "SSH could not connect to the instance",
            Self::Other => "the probe failed",
        })
    }
}

/// Classifies a completed probe from its exit status and stderr.
///
/// The classifier is pure so its contract can be tested without a runner. A
/// publickey denial is recognized wherever it appears in stderr, because `ssh`
/// may print a banner before it. Every other exit 255 is a connection failure,
/// since `ssh` uses 255 for transport errors as well as refusals.
///
/// # Parameters
/// - `status`: the probe's exit status, or `None` when the process ended without one.
/// - `stderr`: the probe's captured standard error text.
///
/// # Returns
/// [`ProbeFailureKind::PermissionDenied`] when `stderr` contains a publickey
/// denial, [`ProbeFailureKind::Connection`] for any other exit status 255, and
/// [`ProbeFailureKind::Other`] otherwise.
///
/// # Examples
///
/// ```
/// use mriya::sync::{ProbeFailureKind, classify_probe};
///
/// let refusal = "Permission denied (publickey).\r\n";
/// assert_eq!(
///     classify_probe(Some(255), refusal),
///     ProbeFailureKind::PermissionDenied
/// );
/// assert_eq!(
///     classify_probe(Some(255), "Connection refused"),
///     ProbeFailureKind::Connection
/// );
/// assert_eq!(classify_probe(Some(1), ""), ProbeFailureKind::Other);
/// ```
#[must_use]
pub fn classify_probe(status: Option<i32>, stderr: &str) -> ProbeFailureKind {
    if stderr.contains("Permission denied (publickey") {
        ProbeFailureKind::PermissionDenied
    } else if status == Some(255) {
        ProbeFailureKind::Connection
    } else {
        ProbeFailureKind::Other
    }
}

/// Everything a readiness timeout reports about what was tried.
///
/// This is one struct rather than an enum's fields because it is the payload of
/// a boxed variant: keeping it separate keeps [`SshReadinessError`] small
/// enough for the orchestrators' `Result` types without boxing their own error
/// type.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SshReadinessTimeout {
    /// User the run authenticates as.
    pub user: String,
    /// Host that was probed.
    pub host: String,
    /// SSH port that was probed.
    pub port: u16,
    /// Identity `ssh` was configured to present.
    pub identity: String,
    /// Total budget the gate was given.
    pub timeout: Duration,
    /// How long the gate actually ran before it gave up.
    ///
    /// This is shorter than `timeout` when a runner's own deadline stopped a
    /// probe early, such as a benchmark attempt that ran out of time.
    pub elapsed: Duration,
    /// Number of probe attempts started.
    pub attempts: u32,
    /// The last completed failure, or a phrase when none completed.
    pub last_probe: String,
    /// The last non-empty stderr line of the last completed probe, if any.
    pub last_stderr_line: String,
    /// Why the last completed probe failed.
    pub kind: ProbeFailureKind,
    /// A cleanup warning from the runner, empty when there is none.
    ///
    /// A non-empty value means a probe reached its deadline but its process
    /// group could not be signalled, so descendants may still be alive.
    pub cleanup_warning: String,
}

impl fmt::Display for SshReadinessTimeout {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "SSH authentication as {user}@{host}:{port} using {identity} did not succeed: \
             {kind}; the gate ran for {elapsed:?} of its {timeout:?} budget after {attempts} \
             attempt(s); last probe: {last_probe}{stderr}{cleanup_warning}. Check that the \
             matching private key is available locally, set \
             `MRIYA_SYNC_SSH_ACCESS=ephemeral`, or check `ssh_user`; a restricted API key \
             cannot list or add project keys.",
            user = self.user,
            host = self.host,
            port = self.port,
            identity = self.identity,
            kind = self.kind,
            elapsed = self.elapsed,
            timeout = self.timeout,
            attempts = self.attempts,
            last_probe = self.last_probe,
            stderr = if self.last_stderr_line.is_empty() {
                String::new()
            } else {
                format!("; last stderr: {}", self.last_stderr_line)
            },
            cleanup_warning = self.cleanup_warning
        )
    }
}

/// Errors raised while waiting for authenticated SSH access.
#[derive(Clone, Debug, Eq, Error, PartialEq)]
pub enum SshReadinessError {
    /// Authentication did not succeed before the deadline passed.
    #[error("{0}")]
    Timeout(Box<SshReadinessTimeout>),
    /// The probe could not run at all.
    #[error("SSH readiness probe could not run: {source}")]
    Command {
        /// Probe attempts started before this one, including this one.
        attempts: u32,
        /// Time the gate had spent when the probe could not run.
        elapsed: Duration,
        /// Failure to spawn the probe or configure its identity.
        #[source]
        source: SyncError,
    },
}

impl From<SshReadinessError> for AccessReadinessFailure {
    /// Translates the adapter's diagnostic into the domain failure.
    ///
    /// The detailed text, including the SSH identity and last probe, stays in
    /// the reason so operators keep the diagnostic while callers receive
    /// domain fields. A probe that could not start keeps the retry state it
    /// reached, so a failure after earlier completed probes still reports how
    /// many ran and how long the gate had spent.
    fn from(err: SshReadinessError) -> Self {
        match err {
            SshReadinessError::Timeout(timeout) => {
                Self::new(timeout.attempts, timeout.elapsed, timeout.to_string())
            }
            SshReadinessError::Command {
                attempts,
                elapsed,
                source,
            } => Self::new(
                attempts,
                elapsed,
                format!("SSH authentication could not run: {source}"),
            ),
        }
    }
}

/// The last completed probe that did not authenticate.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct ProbeFailure {
    /// Exit status reported by `ssh`, when it reported one.
    pub(super) status: Option<i32>,
    /// Trimmed standard error from the probe.
    pub(super) stderr: String,
    /// Classification of the failure.
    pub(super) kind: ProbeFailureKind,
}

impl ProbeFailure {
    /// Reduces a completed probe to the status and stderr a timeout reports.
    pub(super) fn from_output(output: &RemoteCommandOutput) -> Self {
        let stderr = output.stderr.trim().to_owned();
        Self {
            status: output.exit_code,
            kind: classify_probe(output.exit_code, &stderr),
            stderr,
        }
    }

    /// Returns the last non-empty stderr line, or an empty string.
    fn last_stderr_line(&self) -> String {
        self.stderr
            .lines()
            .rev()
            .map(str::trim)
            .find(|line| !line.is_empty())
            .unwrap_or("")
            .to_owned()
    }
}

impl fmt::Display for ProbeFailure {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let stderr = if self.stderr.is_empty() {
            "no stderr"
        } else {
            self.stderr.as_str()
        };
        match self.status {
            Some(code) => write!(formatter, "exit status {code}: {stderr}"),
            None => write!(formatter, "no exit status: {stderr}"),
        }
    }
}

/// The destination and identity a readiness failure reports.
#[derive(Clone, Debug)]
pub(super) struct ReadinessTarget {
    /// User the run authenticates as.
    pub(super) user: String,
    /// Host that is probed.
    pub(super) host: String,
    /// SSH port that is probed.
    pub(super) port: u16,
    /// Identity `ssh` presents.
    pub(super) identity: String,
    /// Total budget the gate was given.
    pub(super) timeout: Duration,
}

/// The retry state a readiness timeout reports.
#[derive(Default)]
pub(super) struct ReadinessOutcome {
    /// Number of probe attempts started.
    pub(super) attempts: u32,
    /// The last completed probe that failed.
    pub(super) last_probe: Option<ProbeFailure>,
    /// A cleanup warning reported by the runner, empty when none.
    pub(super) cleanup_warning: String,
}

impl ReadinessOutcome {
    /// Builds the timeout error for this outcome after `elapsed`.
    pub(super) fn into_timeout(
        self,
        target: &ReadinessTarget,
        elapsed: Duration,
    ) -> SshReadinessError {
        let last_stderr_line = self
            .last_probe
            .as_ref()
            .map_or_else(String::new, ProbeFailure::last_stderr_line);
        let kind = self
            .last_probe
            .as_ref()
            .map_or(ProbeFailureKind::Other, |probe| probe.kind);
        let last_probe = self.last_probe.map_or_else(
            || String::from("no completed probe"),
            |probe| probe.to_string(),
        );
        SshReadinessError::Timeout(Box::new(SshReadinessTimeout {
            user: target.user.clone(),
            host: target.host.clone(),
            port: target.port,
            identity: target.identity.clone(),
            timeout: target.timeout,
            elapsed,
            attempts: self.attempts,
            last_probe,
            last_stderr_line,
            kind,
            cleanup_warning: self.cleanup_warning,
        }))
    }
}
