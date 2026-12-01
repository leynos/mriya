//! Authenticated SSH readiness.
//!
//! A TCP connection to the SSH port proves only that something is listening.
//! On a fresh instance the account's key may not be installed yet, so the port
//! can accept connections while authentication still fails. This module waits
//! for a real command to succeed as the configured user, bounded by one
//! deadline, and reports what was tried when it does not.

use std::{fmt, time::Duration};

use mockable::{DefaultEnv, Env};
use thiserror::Error;
use tokio::time::{Instant, sleep};

use super::{
    CommandRunner,
    RemoteCommandOutput,
    SyncError,
    Syncer,
    util::{expand_tilde_with_home, home_from_env},
};
use crate::backend::InstanceNetworking;

/// Default delay between authenticated readiness probes.
pub const DEFAULT_SSH_READINESS_INTERVAL: Duration = Duration::from_secs(5);

/// Default total time allowed for authenticated readiness.
pub const DEFAULT_SSH_READINESS_TIMEOUT: Duration = Duration::from_secs(300);

/// Command whose success proves the configured user can authenticate.
///
/// `true` is a shell builtin that does nothing and needs no working directory,
/// so a failure cannot be mistaken for a missing project path.
const AUTHENTICATION_PROBE: &str = "true";

/// Description used when SSH falls back to its own identity search.
pub(super) const DEFAULT_IDENTITY_DESCRIPTION: &str =
    "the default SSH identities (for example ~/.ssh/id_ed25519)";

/// Timing for the authenticated readiness gate.
///
/// The defaults use the same 300-second budget and five-second interval as the
/// Scaleway backend's TCP readiness settings, but the gate receives that budget
/// in addition to the TCP pre-gate. A TCP probe that finishes early simply
/// leaves the whole 300 seconds to authentication, so the combined readiness
/// phase can last longer than either wait alone.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SshReadinessPolicy {
    /// Delay between probes.
    interval: Duration,
    /// Total time allowed before the gate gives up.
    timeout: Duration,
}

impl SshReadinessPolicy {
    /// Creates a policy that probes every `interval` for at most `timeout`.
    ///
    /// # Examples
    ///
    /// ```
    /// use std::time::Duration;
    ///
    /// use mriya::sync::SshReadinessPolicy;
    ///
    /// let policy = SshReadinessPolicy::new(Duration::from_secs(1), Duration::from_secs(30));
    /// assert_eq!(policy.interval(), Duration::from_secs(1));
    /// assert_eq!(policy.timeout(), Duration::from_secs(30));
    /// ```
    #[must_use]
    pub const fn new(interval: Duration, timeout: Duration) -> Self { Self { interval, timeout } }

    /// Returns the delay between probes.
    #[must_use]
    pub const fn interval(&self) -> Duration { self.interval }

    /// Returns the total time allowed for authentication.
    #[must_use]
    pub const fn timeout(&self) -> Duration { self.timeout }
}

impl Default for SshReadinessPolicy {
    fn default() -> Self {
        Self::new(
            DEFAULT_SSH_READINESS_INTERVAL,
            DEFAULT_SSH_READINESS_TIMEOUT,
        )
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
        /// Failure to spawn the probe or configure its identity.
        #[source]
        source: SyncError,
    },
}

/// The last completed probe that did not authenticate.
#[derive(Clone, Debug, Eq, PartialEq)]
struct ProbeFailure {
    /// Exit status reported by `ssh`, when it reported one.
    status: Option<i32>,
    /// Trimmed standard error from the probe.
    stderr: String,
}

impl ProbeFailure {
    /// Reduces a completed probe to the status and stderr a timeout reports.
    fn from_output(output: &RemoteCommandOutput) -> Self {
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
struct ReadinessTarget {
    /// User the run authenticates as.
    user: String,
    /// Host that is probed.
    host: String,
    /// SSH port that is probed.
    port: u16,
    /// Identity `ssh` presents.
    identity: String,
    /// Total budget the gate was given.
    timeout: Duration,
}

/// The retry state a readiness timeout reports.
#[derive(Default)]
struct ReadinessOutcome {
    /// Number of probe attempts started.
    attempts: u32,
    /// The last completed probe that failed.
    last_probe: Option<ProbeFailure>,
    /// A cleanup warning reported by the runner, empty when none.
    cleanup_warning: String,
}

impl ReadinessOutcome {
    /// Builds the timeout error for this outcome after `elapsed`.
    fn into_timeout(self, target: &ReadinessTarget, elapsed: Duration) -> SshReadinessError {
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

impl<R: CommandRunner> Syncer<R> {
    /// Runs the authentication probe under `deadline`, reading `HOME` from
    /// `env`.
    ///
    /// Split from [`Syncer::run_remote_raw_until`] so the readiness gate can be
    /// tested with an injected environment rather than a process-wide one, and
    /// so the probe command cannot drift between its documented and executed
    /// forms.
    fn probe_until_with_env(
        &self,
        networking: &InstanceNetworking,
        deadline: std::time::Instant,
        env: &impl Env,
    ) -> Result<RemoteCommandOutput, SyncError> {
        let args = self.build_ssh_args(networking, AUTHENTICATION_PROBE, env)?;
        self.runner
            .run_until(&self.config.ssh_bin, &args, deadline)
            .map(RemoteCommandOutput::from)
    }

    /// Describes the identity SSH will authenticate with for this
    /// configuration.
    ///
    /// A configured `ssh_identity_file` is named as the path `ssh` receives,
    /// with a leading `~/` expanded through `env` exactly as
    /// `Syncer::common_ssh_options` expands it. With no identity configured,
    /// the description names SSH's default identity search, so a readiness
    /// failure says what was actually tried rather than leaving the reader to
    /// guess.
    ///
    /// # Errors
    ///
    /// Returns [`SyncError::HomeUnavailable`] when the configured identity
    /// needs a `HOME` that `env` cannot decode.
    pub(super) fn identity_description(&self, env: &impl Env) -> Result<String, SyncError> {
        let Some(identity_file) = self.config.ssh_identity_file.as_deref() else {
            return Ok(String::from(DEFAULT_IDENTITY_DESCRIPTION));
        };
        let home =
            home_from_env(env, identity_file).map_err(|source| SyncError::HomeUnavailable {
                path: identity_file.to_owned(),
                source,
            })?;
        Ok(expand_tilde_with_home(identity_file, home.as_deref()))
    }

    /// Waits until the configured user can authenticate over SSH.
    ///
    /// A TCP connection to the port proves only that something is listening.
    /// On a fresh instance the account's key may not be installed yet, so this
    /// gate runs `true` as the configured user and treats only exit status 0 as
    /// ready. Every other completed probe, including an authentication failure
    /// with status 255, is retried until the policy's deadline.
    ///
    /// # Errors
    ///
    /// Returns [`SshReadinessError::Timeout`] when no authenticated probe
    /// succeeds before the deadline, and [`SshReadinessError::Command`] when a
    /// probe cannot run at all, including an identity path whose `HOME` cannot
    /// be decoded.
    pub async fn wait_for_authenticated_ssh(
        &self,
        networking: &InstanceNetworking,
        policy: SshReadinessPolicy,
    ) -> Result<(), SshReadinessError> {
        self.wait_for_authenticated_ssh_with_env(networking, policy, &DefaultEnv)
            .await
    }

    /// Runs the readiness gate, reading `HOME` from `env`.
    ///
    /// Split from [`Syncer::wait_for_authenticated_ssh`] so tests can inject an
    /// environment rather than mutate the process-wide one.
    pub(super) async fn wait_for_authenticated_ssh_with_env<E: Env>(
        &self,
        networking: &InstanceNetworking,
        policy: SshReadinessPolicy,
        env: &E,
    ) -> Result<(), SshReadinessError> {
        let identity = self
            .identity_description(env)
            .map_err(|source| SshReadinessError::Command { source })?;
        let target = ReadinessTarget {
            user: self.config.ssh_user.clone(),
            host: networking.public_ip.to_string(),
            port: networking.ssh_port,
            identity,
            timeout: policy.timeout(),
        };
        let gate_started = Instant::now();
        let deadline = gate_started + policy.timeout();
        let mut outcome = ReadinessOutcome::default();

        while let Some(attempt_deadline) = next_attempt_deadline(deadline) {
            outcome.attempts += 1;
            match self.probe_until_with_env(networking, attempt_deadline, env) {
                // A runner that ignores the per-call deadline can still return
                // success after the gate's budget is spent. That is a timeout,
                // not readiness within the deadline, so remote work must not
                // start on it.
                Ok(output)
                    if output.exit_code == Some(0) && next_attempt_deadline(deadline).is_some() =>
                {
                    return Ok(());
                }
                Ok(output) if output.exit_code == Some(0) => break,
                Ok(output) => outcome.last_probe = Some(ProbeFailure::from_output(&output)),
                Err(SyncError::DeadlineExceeded { stop_note, .. }) => {
                    // Keep the runner's cleanup warning: the group could not be
                    // signalled, so descendants may remain alive.
                    outcome.cleanup_warning = stop_note;
                    break;
                }
                Err(source) => return Err(SshReadinessError::Command { source }),
            }

            let Some(pause) = attempt_pause(deadline, policy.interval()) else {
                break;
            };
            sleep(pause).await;
        }

        Err(outcome.into_timeout(&target, gate_started.elapsed()))
    }
}

/// Returns the deadline for the next attempt, or `None` once it is spent.
///
/// The remaining budget becomes the attempt's own deadline, so a runner that
/// honours per-call deadlines stops a probe at the gate's deadline. No attempt
/// starts after the deadline. A runner that ignores the deadline can outlive
/// it; the gate then rejects that result, but it cannot interrupt the call.
fn next_attempt_deadline(deadline: Instant) -> Option<std::time::Instant> {
    let remaining = deadline.checked_duration_since(Instant::now())?;
    if remaining.is_zero() {
        return None;
    }
    // Return the stored deadline rather than rebuilding it from a second clock
    // reading: the two readings could differ, letting the probe bound fall
    // later than the gate deadline it is supposed to equal.
    Some(deadline.into_std())
}

/// Returns how long to wait before the next attempt, or `None` at the deadline.
///
/// Waiting the smaller of the interval and the remaining budget keeps the gate
/// from sleeping past its own deadline when the two disagree.
fn attempt_pause(deadline: Instant, interval: Duration) -> Option<Duration> {
    let remaining = deadline.checked_duration_since(Instant::now())?;
    (!remaining.is_zero()).then(|| interval.min(remaining))
}
