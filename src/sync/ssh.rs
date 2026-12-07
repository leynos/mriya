//! SSH invocation helpers and the bounded raw-command entry points.
//!
//! Every SSH call funnels through [`Syncer::run_ssh`], which owns argument
//! construction, identity expansion, the guest deadline wrapper and the
//! optional per-call deadline. The readiness probe injects its environment;
//! the public entry points use `DefaultEnv`.

use std::{ffi::OsString, time::Instant};

use mockable::{DefaultEnv, Env};

use super::{
    CacheMountOutcome,
    CommandRunner,
    RemoteCommandOutput,
    SyncError,
    Syncer,
    mount_cache_command,
    remote_command,
    util::{encode_remote_shell, expand_tilde_with_home, home_from_env},
};
use crate::backend::InstanceNetworking;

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
        self.run_ssh(
            &SshCall {
                networking,
                command: remote_command,
                deadline: None,
            },
            env,
        )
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
        self.run_ssh_captured(
            &SshCall {
                networking,
                command: remote_command,
                deadline: None,
            },
            env,
        )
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
        self.run_ssh(
            &SshCall {
                networking,
                command: call.command,
                deadline: Some(call.deadline),
            },
            env,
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
        env: &(impl Env + ?Sized),
    ) -> Result<CacheMountOutcome, SyncError> {
        let command = mount_cache_command(&self.config);
        let output = self.run_ssh(
            &SshCall {
                networking,
                command: &command,
                deadline: None,
            },
            env,
        )?;
        let host = networking.public_ip.to_string();
        Ok(CacheMountOutcome::classify(
            &output,
            &self.config.ssh_user,
            &host,
            networking.ssh_port,
        ))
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

    /// Builds the `ssh` argument list for one remote command.
    ///
    /// # Errors
    ///
    /// Returns [`SyncError::HomeUnavailable`] when the configured identity
    /// file starts with `~/` and `HOME` cannot be decoded, because
    /// `ssh` would otherwise be handed the literal path `~/…` and fail for a
    /// reason the user cannot act on.
    pub(super) fn build_ssh_args(
        &self,
        networking: &InstanceNetworking,
        remote_command: &str,
        env: &(impl Env + ?Sized),
    ) -> Result<Vec<OsString>, SyncError> {
        let mut args = self.common_ssh_options(networking.ssh_port, env)?;
        args.push(OsString::from(format!(
            "{}@{}",
            self.config.ssh_user, networking.public_ip
        )));
        args.push(OsString::from(remote_command));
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
        let mut args = vec![OsString::from("-p"), OsString::from(port.to_string())];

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

    /// Builds the `--rsh` value rsync uses to reach the instance.
    ///
    /// Every token is encoded with rsync's own remote-shell quoting rather
    /// than joined with bare spaces, so a configured path containing a space
    /// or option syntax cannot split into extra transport arguments.
    ///
    /// # Errors
    ///
    /// Returns [`SyncError::HomeUnavailable`] for the same reason as
    /// [`Syncer::common_ssh_options`], because this delegates to it.
    pub(super) fn build_remote_shell(
        &self,
        port: u16,
        env: &(impl Env + ?Sized),
    ) -> Result<String, SyncError> {
        let mut tokens = vec![self.config.ssh_bin.clone()];
        tokens.extend(
            self.common_ssh_options(port, env)?
                .iter()
                .map(|arg| arg.to_string_lossy().into_owned()),
        );
        Ok(encode_remote_shell(&tokens))
    }

    /// Wraps `remote_command` in the configured shell invocation.
    pub(super) fn build_remote_command(&self, remote_command: &str) -> String {
        remote_command::build_remote_command_with_env(
            &self.config,
            self.source_environment.as_ref(),
            remote_command,
        )
    }
}
