//! SSH invocation helpers and the bounded raw-command entry points.
//!
//! Every SSH call funnels through [`Syncer::run_ssh`], which owns argument
//! construction, identity expansion, the guest deadline wrapper and the
//! optional per-call deadline. The readiness probe injects its environment;
//! the public entry points use `DefaultEnv`.

use std::time::{Duration, Instant};

use mockable::{DefaultEnv, Env};

use super::{
    CacheMountOutcome,
    CommandRunner,
    RemoteCommandOutput,
    SyncError,
    Syncer,
    mount_cache_command,
    remote_command::{self, CacheReleaseError, release_cache_command, remote_status_detail},
};
use crate::backend::InstanceNetworking;

mod args;

/// Longest the cache release may take before its SSH child is terminated.
const CACHE_RELEASE_TIMEOUT: Duration = Duration::from_secs(60);

/// A remote command and the absolute deadline that bounds it.
///
/// Grouped so the bounded env-accepting entry point stays within the argument
/// budget while stating both parts of the call it wraps.
pub struct BoundedRemoteCommand<'a> {
    /// Command passed verbatim to the remote shell.
    pub command: &'a str,
    /// Absolute time by which the child must finish.
    pub deadline: Instant,
}

/// One SSH invocation: where it goes, what it runs, and how it is bounded.
pub(super) struct SshCall<'a> {
    /// Destination the call targets.
    pub(super) networking: &'a InstanceNetworking,
    /// Command passed verbatim to the remote shell.
    pub(super) command: &'a str,
    /// Absolute deadline for the child; `None` lets it finish on its own.
    pub(super) deadline: Option<Instant>,
}

impl<'a> SshCall<'a> {
    /// Names a call that lets the child finish on its own.
    pub(super) const fn unbounded(networking: &'a InstanceNetworking, command: &'a str) -> Self {
        Self {
            networking,
            command,
            deadline: None,
        }
    }

    /// Names a call bounded by the supplied remote command's deadline.
    pub(super) const fn bounded(
        networking: &'a InstanceNetworking,
        call: &'a BoundedRemoteCommand<'a>,
    ) -> Self {
        Self {
            networking,
            command: call.command,
            deadline: Some(call.deadline),
        }
    }
}

impl<R: CommandRunner> Syncer<R> {
    /// Executes `remote_command` over SSH and returns the remote exit code.
    ///
    /// # Errors
    ///
    /// Propagates any failure to spawn or execute the SSH command from the
    /// configured [`CommandRunner`].
    ///
    /// # Security
    ///
    /// `remote_command` is not escaped; only the working directory component is
    /// shell-escaped. Ensure any caller-provided arguments are validated or
    /// quoted upstream.
    pub fn run_remote(
        &self,
        networking: &InstanceNetworking,
        remote_command: &str,
    ) -> Result<RemoteCommandOutput, SyncError> {
        self.run_remote_with_env(networking, remote_command, &DefaultEnv)
    }

    /// Executes `remote_command` over SSH, reading `HOME` from `env`.
    ///
    /// # Errors
    ///
    /// Returns the same failures as [`Syncer::run_remote`].
    pub fn run_remote_with_env(
        &self,
        networking: &InstanceNetworking,
        remote_command: &str,
        env: &(impl Env + ?Sized),
    ) -> Result<RemoteCommandOutput, SyncError> {
        let wrapped = self.build_remote_command(remote_command);
        self.run_remote_raw_with_env(networking, &wrapped, env)
    }

    /// Executes `remote_command` over SSH without applying the working
    /// directory prefix or cache routing preamble.
    ///
    /// # Errors
    ///
    /// Propagates any failure to spawn or execute the SSH command.
    ///
    /// # Security
    ///
    /// `remote_command` is passed verbatim to the SSH client. Ensure any
    /// caller-provided arguments are validated or quoted upstream.
    pub fn run_remote_raw(
        &self,
        networking: &InstanceNetworking,
        remote_command: &str,
    ) -> Result<RemoteCommandOutput, SyncError> {
        self.run_remote_raw_with_env(networking, remote_command, &DefaultEnv)
    }

    /// Executes a raw remote command, reading `HOME` from `env`.
    ///
    /// # Errors
    ///
    /// Returns the same failures as [`Syncer::run_remote_raw`].
    pub fn run_remote_raw_with_env(
        &self,
        networking: &InstanceNetworking,
        remote_command: &str,
        env: &(impl Env + ?Sized),
    ) -> Result<RemoteCommandOutput, SyncError> {
        self.run_ssh(&SshCall::unbounded(networking, remote_command), env)
    }

    /// Executes a raw remote command and captures its output quietly.
    ///
    /// Unlike [`Syncer::run_remote_raw`], a streaming runner does not forward
    /// the streams: the caller is parsing the output, so showing it would add
    /// noise to an otherwise attributable run.
    ///
    /// # Errors
    ///
    /// Propagates any failure to spawn or execute the SSH command.
    pub fn run_remote_raw_captured(
        &self,
        networking: &InstanceNetworking,
        remote_command: &str,
    ) -> Result<RemoteCommandOutput, SyncError> {
        self.run_remote_raw_captured_with_env(networking, remote_command, &DefaultEnv)
    }

    /// Executes a raw remote command quietly, reading `HOME` from `env`.
    ///
    /// # Errors
    ///
    /// Returns the same failures as [`Syncer::run_remote_raw_captured`].
    pub fn run_remote_raw_captured_with_env(
        &self,
        networking: &InstanceNetworking,
        remote_command: &str,
        env: &(impl Env + ?Sized),
    ) -> Result<RemoteCommandOutput, SyncError> {
        self.run_ssh_captured(&SshCall::unbounded(networking, remote_command), env)
    }

    /// Executes `remote_command` over SSH, stopping it at `deadline`.
    ///
    /// The deadline bounds this call alone. A runner that does not override
    /// [`CommandRunner::run_until`] may ignore it, so the bound is only as
    /// strong as the runner in use; the process-backed runners honour it.
    ///
    /// # Errors
    ///
    /// Propagates any failure to spawn or execute the SSH command, including
    /// [`SyncError::DeadlineExceeded`] when the child is stopped.
    pub fn run_remote_raw_until(
        &self,
        networking: &InstanceNetworking,
        remote_command: &str,
        deadline: Instant,
    ) -> Result<RemoteCommandOutput, SyncError> {
        self.run_remote_raw_until_with_env(
            networking,
            &BoundedRemoteCommand {
                command: remote_command,
                deadline,
            },
            &DefaultEnv,
        )
    }

    /// Executes `remote_command` over SSH, bounded by `deadline`, reading
    /// `HOME` from `env`.
    ///
    /// # Errors
    ///
    /// Returns the same failures as [`Syncer::run_remote_raw_until`].
    pub fn run_remote_raw_until_with_env(
        &self,
        networking: &InstanceNetworking,
        call: &BoundedRemoteCommand<'_>,
        env: &(impl Env + ?Sized),
    ) -> Result<RemoteCommandOutput, SyncError> {
        self.run_ssh(&SshCall::bounded(networking, call), env)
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
        env: &(impl Env + ?Sized),
    ) -> Result<CacheMountOutcome, SyncError> {
        let command = mount_cache_command(&self.config);
        let output = self.run_ssh(&SshCall::unbounded(networking, &command), env)?;
        // A guest wrapper that stopped the mount at the deadline is an expiry,
        // not a mount the volume rejected. `classify` only sees the status, so
        // the wrapper outcome is checked first, as the `mkdir` path does.
        if output.wrapper == crate::sync::WrapperOutcome::DeadlineExceeded {
            return Err(SyncError::DeadlineExceeded {
                program: String::from("mount"),
                stop_note: String::new(),
            });
        }
        let host = networking.public_ip.to_string();
        Ok(CacheMountOutcome::classify(
            &output,
            &self.config.ssh_user,
            &host,
            networking.ssh_port,
        ))
    }

    /// Releases the cache volume before cleanup so the guest stops writing.
    ///
    /// The adapter owns the shell payload and turns the raw status into a
    /// typed outcome: callers receive `Ok(())` only when the release command
    /// exited successfully. A non-zero status and a transport failure are
    /// distinguished, while the orchestrator decides how to present either as
    /// a warning. `env` supplies `HOME` for a `~/` identity, exactly as for
    /// the mount and workload calls.
    ///
    /// # Errors
    ///
    /// Returns [`CacheReleaseError::CommandFailed`] when the remote command
    /// ran but exited unsuccessfully, or [`CacheReleaseError::Transport`] when
    /// the SSH call could not run or was stopped at the release deadline.
    pub(crate) fn release_cache(
        &self,
        networking: &InstanceNetworking,
        env: &(impl Env + ?Sized),
    ) -> Result<(), CacheReleaseError> {
        let command = release_cache_command(&self.config.volume_mount_path);
        // A stalled unmount must not stop cleanup: the volume is detached
        // next, and the warning already explains the failure.
        let deadline = Instant::now() + CACHE_RELEASE_TIMEOUT;
        let call = BoundedRemoteCommand {
            command: &command,
            deadline,
        };
        match self.run_remote_raw_until_with_env(networking, &call, env) {
            Ok(output) if output.exit_code == Some(0) => Ok(()),
            Ok(output) => Err(CacheReleaseError::CommandFailed {
                detail: remote_status_detail(&output),
            }),
            Err(error) => Err(CacheReleaseError::Transport {
                message: error.to_string(),
            }),
        }
    }

    /// Runs one SSH call, bounded when the call carries a deadline.
    ///
    /// Every SSH invocation goes through this helper, so the argument form,
    /// identity expansion, guest deadline wrapper and deadline handling
    /// cannot drift between callers.
    pub(super) fn run_ssh(
        &self,
        call: &SshCall<'_>,
        env: &(impl Env + ?Sized),
    ) -> Result<RemoteCommandOutput, SyncError> {
        self.run_ssh_with(call, env, false)
    }

    /// Runs one SSH call quietly, for a caller that parses the output.
    pub(super) fn run_ssh_captured(
        &self,
        call: &SshCall<'_>,
        env: &(impl Env + ?Sized),
    ) -> Result<RemoteCommandOutput, SyncError> {
        self.run_ssh_with(call, env, true)
    }

    /// Runs one SSH call, choosing the quiet or forwarded runner method.
    fn run_ssh_with(
        &self,
        call: &SshCall<'_>,
        env: &(impl Env + ?Sized),
        captured: bool,
    ) -> Result<RemoteCommandOutput, SyncError> {
        let deadline = match (self.command_deadline, call.deadline) {
            (Some(configured), Some(requested)) => Some(configured.min(requested)),
            (configured, requested) => configured.or(requested),
        };
        if deadline.is_some() && !self.runner.supports_deadlines() {
            return Err(SyncError::DeadlineUnsupported {
                program: self.config.ssh_bin.clone(),
            });
        }
        // Only the declared attempt lifetime wraps the guest command. A
        // per-call deadline bounds the local child through the runner, and a
        // readiness probe must stay the plain command it advertises.
        let bounded = self.command_deadline.map_or_else(
            || remote_command::unbounded_channel(call.command),
            |limit| remote_command::wrapper_channel(call.command, limit),
        );
        let args = self.build_ssh_args(call.networking, &bounded.command, env)?;
        let output = match (captured, deadline) {
            (true, Some(limit)) => {
                self.runner
                    .run_captured_until(&self.config.ssh_bin, &args, limit)?
            }
            (true, None) => self.runner.run_captured(&self.config.ssh_bin, &args)?,
            (false, Some(limit)) => self.runner.run_until(&self.config.ssh_bin, &args, limit)?,
            (false, None) => self.runner.run(&self.config.ssh_bin, &args)?,
        };

        // The wrapper's own result is classified from the marker it generated
        // for this command, so a workload cannot spoof a deadline stop.
        let wrapper = bounded.classify(remote_command::CommandResult {
            code: output.code,
            stderr: &output.stderr,
        });
        Ok(RemoteCommandOutput {
            exit_code: output.code,
            stdout: output.stdout,
            stderr: output.stderr,
            wrapper,
        })
    }
}
