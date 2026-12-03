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
             the gate ran for {elapsed:?} of its {timeout:?} budget after {attempts} \
             attempt(s); last probe: {last_probe}{cleanup_warning}",
            user = self.user,
            host = self.host,
            port = self.port,
            identity = self.identity,
            elapsed = self.elapsed,
            timeout = self.timeout,
            attempts = self.attempts,
            last_probe = self.last_probe,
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
}

impl ProbeFailure {
    /// Reduces a completed probe to the status and stderr a timeout reports.
    pub(super) fn from_output(output: &RemoteCommandOutput) -> Self {
        Self {
            status: output.exit_code,
            stderr: output.stderr.trim().to_owned(),
        }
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
        SshReadinessError::Timeout(Box::new(SshReadinessTimeout {
            user: target.user.clone(),
            host: target.host.clone(),
            port: target.port,
            identity: target.identity.clone(),
            timeout: target.timeout,
            elapsed,
            attempts: self.attempts,
            last_probe: self.last_probe.map_or_else(
                || String::from("no completed probe"),
                |probe| probe.to_string(),
            ),
            cleanup_warning: self.cleanup_warning,
        }))
    }
}
