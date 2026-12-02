//! SSH invocation helpers and the bounded raw-command entry points.
//!
//! Every SSH call funnels through [`Syncer::run_ssh`], which owns argument
//! construction, identity expansion and the optional deadline. The readiness
//! probe injects its environment; the public entry points use `DefaultEnv`.

use std::time::Instant;

use mockable::{DefaultEnv, Env};

use super::{
    CacheMountOutcome,
    CommandRunner,
    RemoteCommandOutput,
    SyncError,
    Syncer,
    mount_cache_command,
};
use crate::backend::InstanceNetworking;

/// One SSH invocation: where it goes, what it runs, and how it is bounded.
pub(super) struct SshCall<'a> {
    /// Destination the call targets.
    pub(super) networking: &'a InstanceNetworking,
    /// Command passed verbatim to the remote shell.
    pub(super) command: &'a str,
    /// Absolute deadline for the child; `None` lets it finish on its own.
    pub(super) deadline: Option<Instant>,
}

impl<R: CommandRunner> Syncer<R> {
    /// Executes `remote_command` over SSH without applying the working
    /// directory prefix or cache routing preamble.
    ///
    /// # Errors
    ///
    /// Propagates any failure to spawn or execute the SSH command from the
    /// configured [`CommandRunner`].
    ///
    /// # Security
    ///
    /// `remote_command` is passed verbatim to the SSH client. Ensure any
    /// caller-provided arguments are validated or quoted upstream.
    ///
    /// # Environment
    ///
    /// A configured `~/` identity is expanded through `HOME` from the process
    /// environment, because this entry point has no injectable environment.
    /// The readiness probe uses the environment-injected internal path, so it
    /// can be exercised with a `mockable::MockEnv`; the cache-mount call
    /// intentionally reads the process environment at this boundary.
    pub fn run_remote_raw(
        &self,
        networking: &InstanceNetworking,
        remote_command: &str,
    ) -> Result<RemoteCommandOutput, SyncError> {
        self.execute_ssh(networking, remote_command)
    }

    /// Executes `remote_command` over SSH, stopping it at `deadline`.
    ///
    /// The deadline is absolute and bounds this call alone. A runner that does
    /// not override [`CommandRunner::run_until`] may ignore it, so the bound is
    /// only as strong as the runner in use; the process-backed runners honour
    /// it, and a benchmark's [`crate::sync::DeadlineCommandRunner`] uses the earlier of the
    /// two deadlines.
    ///
    /// # Errors
    ///
    /// Propagates any failure to spawn or execute the SSH command from the
    /// configured [`CommandRunner`], including
    /// [`SyncError::DeadlineExceeded`] when the child is stopped.
    ///
    /// # Security
    ///
    /// `remote_command` is passed verbatim to the SSH client. Ensure any
    /// caller-provided arguments are validated or quoted upstream.
    pub fn run_remote_raw_until(
        &self,
        networking: &InstanceNetworking,
        remote_command: &str,
        deadline: Instant,
    ) -> Result<RemoteCommandOutput, SyncError> {
        self.run_ssh(
            &SshCall {
                networking,
                command: remote_command,
                deadline: Some(deadline),
            },
            &DefaultEnv,
        )
    }

    /// Mounts the cache volume and classifies the completed call.
    ///
    /// The adapter owns both the shell payload and the SSH status contract, so
    /// callers receive a typed outcome rather than a raw exit status. A
    /// failure to start the call is not a completed mount and stays a
    /// [`SyncError`].
    pub(crate) fn mount_cache(
        &self,
        networking: &InstanceNetworking,
    ) -> Result<CacheMountOutcome, SyncError> {
        let output = self.run_remote_raw(networking, &mount_cache_command(&self.config))?;
        let host = networking.public_ip.to_string();
        Ok(CacheMountOutcome::classify(
            &output,
            &self.config.ssh_user,
            &host,
            networking.ssh_port,
        ))
    }

    /// Runs `command` over ssh and captures its output.
    pub(super) fn execute_ssh(
        &self,
        networking: &InstanceNetworking,
        command: &str,
    ) -> Result<RemoteCommandOutput, SyncError> {
        self.run_ssh(
            &SshCall {
                networking,
                command,
                deadline: None,
            },
            &DefaultEnv,
        )
    }

    /// Runs one SSH call, bounded when the call carries a deadline.
    ///
    /// Every SSH invocation goes through this helper, so the argument form,
    /// identity expansion and deadline handling cannot drift between callers.
    /// `env` supplies `HOME` for a `~/` identity; the public entry points pass
    /// `DefaultEnv` and the readiness probe injects its own.
    pub(super) fn run_ssh(
        &self,
        call: &SshCall<'_>,
        env: &impl Env,
    ) -> Result<RemoteCommandOutput, SyncError> {
        let args = self.build_ssh_args(call.networking, call.command, env)?;
        let output = call.deadline.map_or_else(
            || self.runner.run(&self.config.ssh_bin, &args),
            |deadline| self.runner.run_until(&self.config.ssh_bin, &args, deadline),
        )?;

        Ok(RemoteCommandOutput::from(output))
    }
}
