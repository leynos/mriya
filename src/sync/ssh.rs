//! SSH invocation helpers and the bounded raw-command entry points.
//!
//! Every SSH call funnels through [`Syncer::run_ssh`], which owns argument
//! construction, identity expansion and the optional deadline. The readiness
//! probe injects its environment; the public entry points use `DefaultEnv`.

use std::{ffi::OsString, time::Instant};

use mockable::{DefaultEnv, Env};

use super::{
    CacheMountOutcome,
    CommandRunner,
    RemoteCommandOutput,
    SyncError,
    Syncer,
    mount_cache_command,
    util::{expand_tilde_with_home, home_from_env},
};
use crate::backend::InstanceNetworking;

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
        self.run_ssh(
            &SshCall {
                networking,
                command: remote_command,
                deadline: None,
                extra_options: &[],
            },
            env,
        )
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
            &SshCall {
                networking,
                command: call.command,
                deadline: Some(call.deadline),
                extra_options: &[],
            },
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
        let output = self.run_ssh(
            &SshCall {
                networking,
                command: &command,
                deadline: None,
                extra_options: &[],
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
    /// identity expansion and deadline handling cannot drift between callers.
    /// `env` supplies `HOME` for a `~/` identity; the public entry points pass
    /// `DefaultEnv` and the readiness probe injects its own.
    pub(super) fn run_ssh(
        &self,
        call: &SshCall<'_>,
        env: &(impl Env + ?Sized),
    ) -> Result<RemoteCommandOutput, SyncError> {
        let args = self.build_ssh_args_for_call(call, env)?;
        let output = call.deadline.map_or_else(
            || self.runner.run(&self.config.ssh_bin, &args),
            |deadline| self.runner.run_until(&self.config.ssh_bin, &args, deadline),
        )?;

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
        self.build_ssh_args_for_call(
            &SshCall {
                networking,
                command: remote_command,
                deadline: None,
                extra_options: &[],
            },
            env,
        )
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

        // Keepalive defaults follow the configured options: SSH uses the first
        // value it sees for an option, so a user setting passed by `-o`
        // through the environment takes precedence, while a dropped
        // connection still ends this SSH process with status 255 so
        // collection can start.
        for keepalive in [
            format!("ServerAliveInterval={SSH_KEEPALIVE_INTERVAL_SECONDS}"),
            format!("ServerAliveCountMax={SSH_KEEPALIVE_COUNT_MAX}"),
        ] {
            args.push(OsString::from("-o"));
            args.push(OsString::from(keepalive));
        }

        Ok(args)
    }
}

#[cfg(test)]
mod tests {
    //! Environment injection at the cache-mount boundary.

    use rstest::rstest;

    use super::{CacheMountOutcome, Syncer};
    use crate::{
        backend::InstanceNetworking,
        sync::{
            SyncConfig,
            tests::fixtures::{base_config, networking},
        },
        test_helpers::mock_env,
        test_support::ScriptedRunner,
    };

    /// The mount call expands a `~/` identity through the injected `HOME`.
    #[rstest]
    fn mount_cache_reads_home_from_the_injected_environment(
        base_config: SyncConfig,
        networking: InstanceNetworking,
    ) {
        let runner = ScriptedRunner::new();
        runner.push_success();
        let config = SyncConfig {
            ssh_identity_file: Some(String::from("~/.ssh/id_ed25519")),
            ..base_config
        };
        let syncer = Syncer::new(config, runner.clone()).expect("config should validate");
        let env = mock_env(&[("HOME", "/home/tester")]);

        let outcome = syncer
            .mount_cache(&networking, &env)
            .expect("the scripted mount succeeds");

        assert!(matches!(outcome, CacheMountOutcome::Mounted));
        let invocation = runner
            .invocations()
            .into_iter()
            .next()
            .expect("the mount makes one SSH call");
        let command = invocation.command_string();
        assert!(
            command.contains("/home/tester/.ssh/id_ed25519"),
            "the injected HOME must expand the identity: {command}"
        );
    }
}
