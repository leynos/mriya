//! The authenticated readiness gate's retry loop.
//!
//! Split from the policy, diagnostic, identity and probe construction so each
//! file has one reason to change and stays within the module size budget.

use mockable::Env;
use tokio::time::{Instant, sleep};

use super::{
    super::{CommandRunner, SyncError, Syncer},
    ReadinessCall,
    deadline::{attempt_pause, next_attempt_deadline},
    diagnostics::{ProbeFailure, ReadinessOutcome, ReadinessTarget, SshReadinessError},
    policy::SshReadinessPolicy,
};
use crate::{
    backend::InstanceNetworking,
    run_control::{RunControl, StopReason},
};

/// Why a controlled readiness gate did not complete.
pub(in crate::sync) enum GateError {
    /// The run control recorded a stop.
    Stopped(StopReason),
    /// The gate failed for an authentication or command reason.
    Readiness(SshReadinessError),
}

impl<R: CommandRunner> Syncer<R> {
    /// Runs the readiness gate, reading `HOME` from `env`.
    ///
    /// Split from [`Syncer::wait_for_authenticated_ssh`] so tests and an
    /// orchestrator can inject an environment rather than read the
    /// process-wide one. A probe that cannot start keeps the retry state it
    /// reached, so the failure reports how many attempts ran and how long the
    /// gate had spent.
    pub(in crate::sync) async fn run_readiness_gate_with_policy_and_env<E: Env + ?Sized>(
        &self,
        networking: &InstanceNetworking,
        policy: SshReadinessPolicy,
        env: &E,
    ) -> Result<(), SshReadinessError> {
        match self
            .run_readiness_gate_controlled(
                networking,
                policy,
                &ReadinessCall { env, control: None },
            )
            .await
        {
            Ok(()) => Ok(()),
            Err(GateError::Stopped(_)) => Err(SshReadinessError::Command {
                attempts: 0,
                elapsed: std::time::Duration::ZERO,
                source: SyncError::Cancelled {
                    program: String::from("ssh"),
                    reason: StopReason::Interrupted,
                    stop_note: String::new(),
                },
            }),
            Err(GateError::Readiness(error)) => Err(error),
        }
    }

    /// Runs the readiness gate under an optional shared run control.
    ///
    /// A stop recorded on `control` ends the gate before another probe or
    /// retry wait begins. The probe itself runs through the controlled SSH
    /// path so the child process group is stopped when the run stops.
    pub(in crate::sync) async fn run_readiness_gate_controlled<E: Env + ?Sized>(
        &self,
        networking: &InstanceNetworking,
        policy: SshReadinessPolicy,
        call: &ReadinessCall<'_, E>,
    ) -> Result<(), GateError> {
        let target = self
            .readiness_target(networking, call.env, policy)
            .map_err(GateError::Readiness)?;
        let gate_started = Instant::now();
        let policy_deadline = gate_started + policy.timeout();
        let run_deadline = call
            .control
            .and_then(RunControl::deadline)
            .map(Instant::from_std);
        let deadline = run_deadline.map_or(policy_deadline, |limit| limit.min(policy_deadline));
        let mut outcome = ReadinessOutcome::default();

        while let Some(attempt_deadline) = next_attempt_deadline(deadline) {
            if let Some(reason) = stopped(call.control) {
                return Err(GateError::Stopped(reason));
            }
            outcome.attempts += 1;
            let probe = self.probe_until_with_env(networking, attempt_deadline, call);
            match probe {
                // A runner that ignores the per-call deadline can still return
                // success after the gate's budget is spent. That is a timeout,
                // not readiness within the deadline, so remote work must not
                // start on it.
                Ok(output)
                    if output.exit_code == Some(0) && next_attempt_deadline(deadline).is_some() =>
                {
                    return stopped(call.control)
                        .map_or(Ok(()), |reason| Err(GateError::Stopped(reason)));
                }
                Ok(output) if output.exit_code == Some(0) => break,
                Ok(output) => outcome.last_probe = Some(ProbeFailure::from_output(&output)),
                Err(SyncError::Cancelled { reason, .. }) => {
                    return Err(GateError::Stopped(reason));
                }
                Err(SyncError::DeadlineExceeded { stop_note, .. }) => {
                    // Keep the runner's cleanup warning: the group could not be
                    // signalled, so descendants may remain alive.
                    outcome.cleanup_warning = stop_note;
                    break;
                }
                Err(source) => {
                    return Err(GateError::Readiness(SshReadinessError::Command {
                        attempts: outcome.attempts,
                        elapsed: gate_started.elapsed(),
                        source,
                    }));
                }
            }

            let Some(pause) = attempt_pause(deadline, policy.interval()) else {
                break;
            };
            if let Some(reason) = pause_until_stop(call.control, pause).await {
                return Err(GateError::Stopped(reason));
            }
        }

        if let Some(reason) = stopped(call.control) {
            return Err(GateError::Stopped(reason));
        }
        Err(GateError::Readiness(
            outcome.into_timeout(&target, gate_started.elapsed()),
        ))
    }

    /// Builds the readiness target from the configured identity.
    fn readiness_target<E: Env + ?Sized>(
        &self,
        networking: &InstanceNetworking,
        env: &E,
        policy: SshReadinessPolicy,
    ) -> Result<ReadinessTarget, SshReadinessError> {
        let identity =
            self.identity_description(env)
                .map_err(|source| SshReadinessError::Command {
                    attempts: 0,
                    elapsed: std::time::Duration::ZERO,
                    source,
                })?;
        Ok(ReadinessTarget {
            user: self.config.ssh_user.clone(),
            host: networking.public_ip.to_string(),
            port: networking.ssh_port,
            identity,
            timeout: policy.timeout(),
        })
    }
}

/// Returns the stop reason shared by `control`, when there is one.
fn stopped(control: Option<&RunControl>) -> Option<StopReason> {
    control.and_then(RunControl::poll_stop)
}

/// Waits for a retry pause, returning early when the run is stopped.
async fn pause_until_stop(
    control: Option<&RunControl>,
    pause: std::time::Duration,
) -> Option<StopReason> {
    if let Some(active) = control {
        return active.sleep(pause).await;
    }
    sleep(pause).await;
    None
}
