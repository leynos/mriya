//! SSH invocation helpers and the bounded raw-command entry points.
//!
//! Every SSH call funnels through [`Syncer::run_ssh`], which owns argument
//! construction, identity expansion and the optional deadline. The readiness
//! probe injects its environment; the public entry points use `DefaultEnv`.

use std::{
    ffi::OsString,
    time::{Duration, Instant},
};

use mockable::{DefaultEnv, Env};

use super::{
    CacheMountOutcome,
    CommandRunner,
    RemoteCommandOutput,
    SyncError,
    Syncer,
    mount_cache_command,
    remote_command::{CacheReleaseError, release_cache_command, remote_status_detail},
    util::{expand_tilde_with_home, home_from_env},
};
use crate::backend::InstanceNetworking;

/// Longest the cache release may take before its SSH child is terminated.
const CACHE_RELEASE_TIMEOUT: Duration = Duration::from_secs(60);

/// Seconds SSH waits between keepalive probes.
pub const SSH_KEEPALIVE_INTERVAL_SECONDS: u32 = 15;

/// Missed keepalive probes before SSH reports the connection dropped.
pub const SSH_KEEPALIVE_COUNT_MAX: u32 = 4;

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
    /// Additional SSH options appended after the shared option set.
    pub(super) extra_options: &'a [String],
    /// Whether the child's output is captured without being forwarded to the
    /// process streams.
    pub(super) capture_only: bool,
}

impl<'a> SshCall<'a> {
    /// Builds one SSH invocation from its destination, command, and bound.
    pub(super) const fn new(
        networking: &'a InstanceNetworking,
        command: &'a str,
        deadline: Option<Instant>,
    ) -> Self {
        Self::with_extra_options(networking, command, deadline, &[])
    }

    /// Builds one SSH invocation with extra options appended after the shared
    /// option set.
    ///
    /// Collection uses this to add its `ConnectTimeout` without changing the
    /// direct `ssh` paths.
    pub(super) const fn with_extra_options(
        networking: &'a InstanceNetworking,
        command: &'a str,
        deadline: Option<Instant>,
        extra_options: &'a [String],
    ) -> Self {
        Self {
            networking,
            command,
            deadline,
            extra_options,
            capture_only: false,
        }
    }

    /// Marks this call's output as captured without forwarding.
    ///
    /// Collection commands emit internal metadata, such as the workspace root
    /// identity, that must not reach the workload's stdout.
    pub(super) const fn capture_only(mut self) -> Self {
        self.capture_only = true;
        self
    }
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
    /// environment. A caller with an injected environment, such as an
    /// orchestrator, uses [`Syncer::run_remote_raw_with_env`] instead.
    pub fn run_remote_raw(
        &self,
        networking: &InstanceNetworking,
        remote_command: &str,
    ) -> Result<RemoteCommandOutput, SyncError> {
        self.run_remote_raw_with_env(networking, remote_command, &DefaultEnv)
    }

    /// Executes `remote_command` over SSH, reading `HOME` from `env`.
    ///
    /// The orchestrators pass the environment they carry; the unbounded entry
    /// point above installs `DefaultEnv` for callers without one.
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
        self.run_ssh(&SshCall::new(networking, remote_command, None), env)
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
    /// The orchestrators pass the environment they carry; the unbounded entry
    /// point above installs `DefaultEnv` for callers without one.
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
        self.run_ssh(
            &SshCall::new(networking, call.command, Some(call.deadline)),
            env,
        )
    }

    /// Mounts the cache volume and classifies the completed call.
    ///
    /// The adapter owns both the shell payload and the SSH status contract, so
    /// callers receive a typed outcome rather than a raw exit status. A
    /// failure to start the call is not a completed mount and stays a
    /// [`SyncError`]. `env` supplies `HOME` for a `~/` identity; the
    /// orchestrator passes its environment, and the production constructor
    /// installs `DefaultEnv`, so no process-wide `HOME` is read implicitly.
    pub(crate) fn mount_cache(
        &self,
        networking: &InstanceNetworking,
        env: &(impl Env + ?Sized),
    ) -> Result<CacheMountOutcome, SyncError> {
        let command = mount_cache_command(&self.config);
        let output = self.run_ssh(&SshCall::new(networking, &command, None), env)?;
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
    /// identity expansion and deadline handling cannot drift between callers.
    /// `env` supplies `HOME` for a `~/` identity; the public entry points pass
    /// `DefaultEnv` and the readiness probe injects its own.
    pub(super) fn run_ssh(
        &self,
        call: &SshCall<'_>,
        env: &(impl Env + ?Sized),
    ) -> Result<RemoteCommandOutput, SyncError> {
        let args = self.build_ssh_args_for_call(call, env)?;
        let program = self.config.ssh_bin.as_str();
        let output = match (call.capture_only, call.deadline) {
            (true, None) => self.runner.run_captured(program, &args),
            (true, Some(deadline)) => self.runner.run_captured_until(program, &args, deadline),
            (false, None) => self.runner.run(program, &args),
            (false, Some(deadline)) => self.runner.run_until(program, &args, deadline),
        }?;

        Ok(RemoteCommandOutput::from(output))
    }

    /// Builds the `ssh` argument list for one remote command.
    ///
    /// # Errors
    ///
    /// Returns [`SyncError::HomeUnavailable`] when the configured identity
    /// file starts with `~/` and `HOME` cannot be decoded, because
    /// `ssh` would otherwise be handed the literal path `~/…` and fail for a
    /// reason the user cannot act on.
    #[cfg(test)]
    pub(super) fn build_ssh_args(
        &self,
        networking: &InstanceNetworking,
        remote_command: &str,
        env: &(impl Env + ?Sized),
    ) -> Result<Vec<OsString>, SyncError> {
        self.build_ssh_args_for_call(&SshCall::new(networking, remote_command, None), env)
    }

    /// Builds the `ssh` argument list for `call`, including any extra options.
    ///
    /// Extra options follow the shared options so collection can add a
    /// connection timeout without changing the direct `ssh` paths.
    fn build_ssh_args_for_call(
        &self,
        call: &SshCall<'_>,
        env: &(impl Env + ?Sized),
    ) -> Result<Vec<OsString>, SyncError> {
        let mut args = self.common_ssh_options(call.networking.ssh_port, env)?;
        args.extend(call.extra_options.iter().cloned().map(OsString::from));
        args.push(OsString::from(format!(
            "{}@{}",
            self.config.ssh_user, call.networking.public_ip
        )));
        args.push(OsString::from(call.command));
        Ok(args)
    }

    /// Builds the SSH options shared by `ssh` and the rsync remote shell.
    ///
    /// Reading `HOME` here, rather than inside the expansion, is what keeps
    /// [`expand_tilde_with_home`] free of I/O: this is the boundary that owns
    /// the process-environment lookup, and it reports the failure at the
    /// boundary instead of passing an unexpanded path down to `ssh`.
    ///
    /// # Errors
    ///
    /// Returns [`SyncError::HomeUnavailable`] when the identity file needs a
    /// `HOME` that `env` cannot decode; the error names the configured file
    /// so an undecodable environment is not mistaken for a missing key.
    pub(super) fn common_ssh_options(
        &self,
        port: u16,
        env: &(impl Env + ?Sized),
    ) -> Result<Vec<OsString>, SyncError> {
        // OpenSSH gives `-o` options precedence over configuration files, so
        // Mriya's keepalive defaults live in the generated config passed with
        // `-F`; that file includes the account user configuration and a
        // rewritten system configuration first, which lets user settings
        // override the keepalive fallback.
        let mut args = vec![
            OsString::from("-F"),
            OsString::from(self.ssh_config_path().as_str()),
            OsString::from("-p"),
            OsString::from(port.to_string()),
        ];

        if let Some(ref identity_file) = self.config.ssh_identity_file {
            let home =
                home_from_env(env, identity_file).map_err(|source| SyncError::HomeUnavailable {
                    path: identity_file.clone(),
                    source,
                })?;
            let expanded = expand_tilde_with_home(identity_file, home.as_deref());
            args.push(OsString::from("-i"));
            args.push(OsString::from(expanded));
        }

        if self.config.ssh_batch_mode {
            args.push(OsString::from("-o"));
            args.push(OsString::from("BatchMode=yes"));
        }

        if !self.config.ssh_strict_host_key_checking {
            args.push(OsString::from("-o"));
            args.push(OsString::from("StrictHostKeyChecking=no"));
        }

        if !self.config.ssh_known_hosts_file.trim().is_empty() {
            args.push(OsString::from("-o"));
            args.push(OsString::from(format!(
                "UserKnownHostsFile={}",
                self.config.ssh_known_hosts_file
            )));
        }

        Ok(args)
    }
}
