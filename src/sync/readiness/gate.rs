//! The authenticated readiness gate's retry loop.
//!
//! Split from the policy, diagnostic and probe construction so each file has
//! one reason to change and stays within the module size budget.

use mockable::Env;
use tokio::time::{Instant, sleep};

use super::{
    CommandRunner,
    ProbeFailure,
    ReadinessOutcome,
    ReadinessTarget,
    SshReadinessError,
    SshReadinessPolicy,
    SyncError,
    Syncer,
    attempt_pause,
    next_attempt_deadline,
};
use crate::backend::InstanceNetworking;

impl<R: CommandRunner> Syncer<R> {
    /// Runs the readiness gate, reading `HOME` from `env`.
    ///
    /// Split from [`Syncer::wait_for_authenticated_ssh`] so tests can inject an
    /// environment rather than mutate the process-wide one.
    pub(in crate::sync) async fn wait_for_authenticated_ssh_with_env<E: Env>(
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
