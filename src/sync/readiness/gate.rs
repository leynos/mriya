//! The authenticated readiness gate's retry loop.
//!
//! Split from the policy, diagnostic, identity and probe construction so each
//! file has one reason to change and stays within the module size budget.

use mockable::Env;
use tokio::time::{Instant, sleep};

use super::{
    super::{CommandRunner, SyncError, Syncer},
    deadline::{attempt_pause, next_attempt_deadline},
    diagnostics::{ProbeFailure, ReadinessOutcome, ReadinessTarget, SshReadinessError},
    policy::SshReadinessPolicy,
};
use crate::backend::InstanceNetworking;

impl<R: CommandRunner> Syncer<R> {
    /// Runs the readiness gate, reading `HOME` from `env`.
    ///
    /// Split from [`Syncer::wait_for_authenticated_ssh`] so tests and an
    /// orchestrator can inject an environment rather than read the
    /// process-wide one. A probe that cannot start keeps the retry state it
    /// reached, so the failure reports how many attempts ran and how long the
    /// gate had spent.
    pub(in crate::sync) async fn wait_for_authenticated_ssh_with_policy_and_env<E: Env + ?Sized>(
        &self,
        networking: &InstanceNetworking,
        policy: SshReadinessPolicy,
        env: &E,
    ) -> Result<(), SshReadinessError> {
        let identity =
            self.identity_description(env)
                .map_err(|source| SshReadinessError::Command {
                    attempts: 0,
                    elapsed: std::time::Duration::ZERO,
                    source,
                })?;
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
                Err(source) => {
                    return Err(SshReadinessError::Command {
                        attempts: outcome.attempts,
                        elapsed: gate_started.elapsed(),
                        source,
                    });
                }
            }

            let Some(pause) = attempt_pause(deadline, policy.interval()) else {
                break;
            };
            sleep(pause).await;
        }

        Err(outcome.into_timeout(&target, gate_started.elapsed()))
    }
}
