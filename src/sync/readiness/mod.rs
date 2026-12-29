//! Authenticated SSH readiness.
//!
//! A TCP connection to the SSH port proves only that something is listening.
//! On a fresh instance the account's key may not be installed yet, so the port
//! can accept connections while authentication still fails. This module waits
//! for a real command to succeed as the configured user, bounded by one
//! deadline, and reports what was tried when it does not.
//!
//! The pieces are split by reason to change: [`policy`] owns the timing
//! defaults, [`diagnostics`] the timeout and command diagnostics,
//! [`identity`] the identity description, [`probe`] the probe invocation, and
//! [`gate`] the retry loop.

mod deadline;
mod diagnostics;
mod gate;
mod identity;
mod policy;
mod probe;

// The property tests supply their own clock reading, so only a test build
// names these entry points.
#[cfg(test)]
pub(crate) use deadline::{attempt_pause_at, next_attempt_deadline_at};
pub use diagnostics::{SshReadinessError, SshReadinessTimeout};
#[cfg(test)]
pub(crate) use identity::DEFAULT_IDENTITY_DESCRIPTION;
use mockable::{DefaultEnv, Env};
pub use policy::{
    DEFAULT_SSH_READINESS_INTERVAL,
    DEFAULT_SSH_READINESS_TIMEOUT,
    SshReadinessPolicy,
};

use super::{CommandRunner, Syncer};
use crate::{
    backend::InstanceNetworking,
    readiness::{AccessReadiness, AccessReadinessFailure},
    run_control::{RunControl, StopReason},
};

/// The environment and optional shared control for a readiness call.
pub(crate) struct ReadinessCall<'a, E: Env + ?Sized> {
    /// Environment supplying `HOME` for a `~/` identity.
    pub(crate) env: &'a E,
    /// Shared run control when the call belongs to a controlled run.
    pub(crate) control: Option<&'a RunControl>,
}

/// Why a controlled authenticated-readiness wait did not complete.
pub(crate) enum ControlledReadinessFailure {
    /// The run control recorded a stop before authentication completed.
    Stopped {
        /// Recorded stop reason.
        reason: StopReason,
        /// Cleanup warning from the stopped probe, empty when none.
        stop_note: String,
    },
    /// Authentication did not succeed before the readiness budget expired.
    Failure(AccessReadinessFailure),
}

impl<R: CommandRunner> Syncer<R> {
    /// Waits until the configured user can authenticate over SSH.
    ///
    /// A TCP connection to the port proves only that something is listening.
    /// On a fresh instance the account's key may not be installed yet, so this
    /// gate runs `true` as the configured user and treats only exit status 0 as
    /// ready. Every other completed probe, including an authentication failure
    /// with status 255, is retried until the budget is spent.
    ///
    /// The domain budget is translated here into the adapter's probe policy,
    /// which keeps the retry interval and probe mechanics inside the sync
    /// layer.
    ///
    /// # Errors
    ///
    /// Returns [`AccessReadinessFailure`] when no authenticated probe succeeds
    /// before the deadline, and when a probe cannot run at all, including an
    /// identity path whose `HOME` cannot be decoded.
    pub async fn wait_for_authenticated_ssh(
        &self,
        networking: &InstanceNetworking,
        readiness: AccessReadiness,
    ) -> Result<(), AccessReadinessFailure> {
        self.wait_for_authenticated_ssh_with_env(networking, readiness, &DefaultEnv)
            .await
    }

    /// Waits for authentication, reading `HOME` from `env`.
    ///
    /// Split from [`Syncer::wait_for_authenticated_ssh`] so an orchestrator can
    /// inject its environment rather than read the process-wide one.
    ///
    /// # Errors
    ///
    /// Returns [`AccessReadinessFailure`] for the same reasons as
    /// [`Syncer::wait_for_authenticated_ssh`].
    pub async fn wait_for_authenticated_ssh_with_env(
        &self,
        networking: &InstanceNetworking,
        readiness: AccessReadiness,
        env: &(impl Env + ?Sized),
    ) -> Result<(), AccessReadinessFailure> {
        let policy = SshReadinessPolicy::new(DEFAULT_SSH_READINESS_INTERVAL, readiness.budget());
        self.run_readiness_gate_with_policy_and_env(networking, policy, env)
            .await
            .map_err(AccessReadinessFailure::from)
    }

    /// Runs the readiness gate with an explicit adapter policy.
    ///
    /// Retained for callers that control the retry interval as well as the
    /// budget, such as the gate's own tests; workflow code uses
    /// [`Syncer::wait_for_authenticated_ssh`].
    ///
    /// # Errors
    ///
    /// Returns [`SshReadinessError::Timeout`] when no authenticated probe
    /// succeeds before the deadline, and [`SshReadinessError::Command`] when a
    /// probe cannot run at all.
    pub async fn wait_for_authenticated_ssh_with_policy(
        &self,
        networking: &InstanceNetworking,
        policy: SshReadinessPolicy,
    ) -> Result<(), SshReadinessError> {
        self.wait_for_authenticated_ssh_with_policy_and_env(networking, policy, &DefaultEnv)
            .await
    }

    /// Runs the readiness gate with an explicit adapter policy and environment,
    /// reading `HOME` from `env`.
    ///
    /// # Errors
    ///
    /// Returns [`SshReadinessError::Timeout`] when no authenticated probe
    /// succeeds before the deadline, and [`SshReadinessError::Command`] when a
    /// probe cannot run at all.
    pub async fn wait_for_authenticated_ssh_with_policy_and_env(
        &self,
        networking: &InstanceNetworking,
        policy: SshReadinessPolicy,
        env: &(impl Env + ?Sized),
    ) -> Result<(), SshReadinessError> {
        self.run_readiness_gate_with_policy_and_env(networking, policy, env)
            .await
    }

    /// Waits for authentication under an optional shared run control.
    ///
    /// A stop recorded on `control` ends the gate before another probe or
    /// retry wait begins and is reported as
    /// [`ControlledReadinessFailure::Stopped`]; authentication failures keep
    /// their existing diagnostic.
    pub(crate) async fn wait_for_authenticated_ssh_controlled_with_env<E: Env + ?Sized>(
        &self,
        networking: &InstanceNetworking,
        readiness: AccessReadiness,
        call: &ReadinessCall<'_, E>,
    ) -> Result<(), ControlledReadinessFailure> {
        let policy = SshReadinessPolicy::new(DEFAULT_SSH_READINESS_INTERVAL, readiness.budget());
        match self
            .run_readiness_gate_controlled(networking, policy, call)
            .await
        {
            Ok(()) => Ok(()),
            Err(gate::GateError::Stopped { reason, stop_note }) => {
                Err(ControlledReadinessFailure::Stopped { reason, stop_note })
            }
            Err(gate::GateError::Readiness(error)) => {
                Err(ControlledReadinessFailure::Failure(error.into()))
            }
        }
    }
}
