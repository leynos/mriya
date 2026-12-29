//! The authenticated readiness gate's retry loop.
//!
//! Split from the policy, diagnostic, identity and probe construction so each
//! file has one reason to change and stays within the module size budget.

use mockable::Env;
use tokio::time::{Instant, sleep};

use super::{
    super::{CommandRunner, RemoteCommandOutput, SyncError, Syncer},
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
    /// The run control recorded a stop, with any cleanup warning from a
    /// stopped probe.
    Stopped {
        /// Recorded stop reason deciding the exit status.
        reason: StopReason,
        /// Cleanup warning from the stopped probe, empty when none.
        stop_note: String,
    },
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
            Err(GateError::Stopped { reason, stop_note }) => Err(SshReadinessError::Command {
                attempts: 0,
                elapsed: std::time::Duration::ZERO,
                source: SyncError::Cancelled {
                    program: String::from("ssh"),
                    reason,
                    stop_note,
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
        let deadline = gate_deadline(policy, gate_started, call.control);
        let mut outcome = ReadinessOutcome::default();

        while let Some(attempt_deadline) = next_attempt_deadline(deadline) {
            if let Some(reason) = stopped(call.control) {
                return Err(GateError::Stopped {
                    reason,
                    stop_note: String::new(),
                });
            }
            outcome.attempts += 1;
            let probe = self.probe_until_with_env(networking, attempt_deadline, call);
            let mut probe_context = ProbeContext {
                deadline,
                control: call.control,
                gate_started,
                outcome: &mut outcome,
            };
            match self.after_probe(probe, &mut probe_context)? {
                ProbeStep::Ready => return Ok(()),
                ProbeStep::Stop { reason, stop_note } => {
                    return Err(GateError::Stopped { reason, stop_note });
                }
                ProbeStep::Continue => {}
                ProbeStep::DeadlineReached => break,
            }

            let Some(pause) = attempt_pause(deadline, policy.interval()) else {
                break;
            };
            if let Some(reason) = pause_until_stop(call.control, pause).await {
                return Err(GateError::Stopped {
                    reason,
                    stop_note: String::new(),
                });
            }
        }

        if let Some(reason) = stopped(call.control) {
            return Err(GateError::Stopped {
                reason,
                stop_note: std::mem::take(&mut outcome.cleanup_warning),
            });
        }
        Err(GateError::Readiness(
            outcome.into_timeout(&target, gate_started.elapsed()),
        ))
    }

    /// Classifies one probe result into the gate's next step.
    fn after_probe(
        &self,
        probe: Result<RemoteCommandOutput, SyncError>,
        context: &mut ProbeContext<'_>,
    ) -> Result<ProbeStep, GateError> {
        let deadline = context.deadline;
        let control = context.control;
        let gate_started = context.gate_started;
        let outcome = &mut *context.outcome;
        match probe {
            // A runner that ignores the per-call deadline can still return
            // success after the gate's budget is spent. That is a timeout, not
            // readiness within the deadline, so remote work must not start.
            Ok(output)
                if output.exit_code == Some(0) && next_attempt_deadline(deadline).is_some() =>
            {
                Ok(
                    stopped(control).map_or(ProbeStep::Ready, |reason| ProbeStep::Stop {
                        reason,
                        stop_note: String::new(),
                    }),
                )
            }
            Ok(output) if output.exit_code == Some(0) => Ok(ProbeStep::DeadlineReached),
            Ok(output) => {
                outcome.last_probe = Some(ProbeFailure::from_output(&output));
                Ok(ProbeStep::Continue)
            }
            Err(SyncError::Cancelled {
                reason, stop_note, ..
            }) => Ok(ProbeStep::Stop { reason, stop_note }),
            Err(SyncError::DeadlineExceeded { stop_note, .. }) => {
                // Keep the runner's cleanup warning: the group could not be
                // signalled, so descendants may remain alive.
                outcome.cleanup_warning = stop_note;
                Ok(ProbeStep::DeadlineReached)
            }
            Err(source) => Err(GateError::Readiness(SshReadinessError::Command {
                attempts: outcome.attempts,
                elapsed: gate_started.elapsed(),
                source,
            })),
        }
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

/// State shared while classifying one probe result.
struct ProbeContext<'a> {
    /// Gate deadline, bounded by the run deadline.
    deadline: Instant,
    /// Shared run control when the gate belongs to a controlled run.
    control: Option<&'a RunControl>,
    /// When the gate started, used for elapsed-time diagnostics.
    gate_started: Instant,
    /// Accumulated probe outcome for this gate run.
    outcome: &'a mut ReadinessOutcome,
}

/// What the gate should do after one probe attempt.
enum ProbeStep {
    /// The instance authenticated within the gate's budget.
    Ready,
    /// The attempt failed and a later retry may succeed.
    Continue,
    /// A stop was recorded while the attempt ran.
    Stop {
        /// Recorded stop reason deciding the exit status.
        reason: StopReason,
        /// Cleanup warning from the stopped probe, empty when none.
        stop_note: String,
    },
    /// The gate's budget is spent, so no further attempt may start.
    DeadlineReached,
}

/// Returns the gate deadline, limited by the run's deadline when configured.
fn gate_deadline(
    policy: SshReadinessPolicy,
    started: Instant,
    control: Option<&RunControl>,
) -> Instant {
    let policy_deadline = started + policy.timeout();
    control
        .and_then(RunControl::deadline)
        .map(Instant::from_std)
        .map_or(policy_deadline, |limit| limit.min(policy_deadline))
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
