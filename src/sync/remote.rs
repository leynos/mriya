//! Remote command execution over SSH.
//!
//! Kept apart from the local transfer policy: this module owns the SSH option
//! set, the lifetime bound and the cache-routing preamble, while `syncer`
//! owns rsync and destination construction.

use std::ffi::OsString;

use mockable::{DefaultEnv, Env};

use super::{
    Syncer,
    remote_command,
    types::{CommandRunner, RemoteCommandOutput},
    util::{expand_tilde_with_home, home_from_env},
};
use crate::{backend::InstanceNetworking, sync::SyncError};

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
        let remote_cmd_wrapped = self.build_remote_command(remote_command);
        self.execute_ssh(networking, &remote_cmd_wrapped, false)
    }

    /// Executes `remote_command` over SSH without applying the working
    /// directory prefix or cache routing preamble.
    ///
    /// The configured command deadline still applies: when one is set, the
    /// command is wrapped in the guest's `timeout`.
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
    pub fn run_remote_raw(
        &self,
        networking: &InstanceNetworking,
        remote_command: &str,
    ) -> Result<RemoteCommandOutput, SyncError> {
        self.execute_ssh(networking, remote_command, false)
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
    ///
    /// # Security
    ///
    /// `remote_command` is passed verbatim to the SSH client after the
    /// lifetime wrapper, when one is configured.
    pub fn run_remote_raw_captured(
        &self,
        networking: &InstanceNetworking,
        remote_command: &str,
    ) -> Result<RemoteCommandOutput, SyncError> {
        self.execute_ssh(networking, remote_command, true)
    }

    /// Runs `command` over ssh and captures its output.
    fn execute_ssh(
        &self,
        networking: &InstanceNetworking,
        command: &str,
        captured: bool,
    ) -> Result<RemoteCommandOutput, SyncError> {
        let bounded = self.bound_remote_command(command);
        let args = self.build_ssh_args(networking, &bounded.command, &DefaultEnv)?;
        let output = if captured {
            self.runner.run_captured(&self.config.ssh_bin, &args)?
        } else {
            self.runner.run(&self.config.ssh_bin, &args)?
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

    /// Wraps a remote command so it cannot outlive the configured deadline.
    ///
    /// The bound is enforced by the guest's `timeout`, which is part of
    /// coreutils on the supported Ubuntu image. The remaining lifetime is
    /// read at invocation time, so a sequence of commands shares one budget.
    /// An unbounded command gets an empty marker channel that classifies
    /// every result as a workload result.
    fn bound_remote_command(&self, command: &str) -> remote_command::WrapperChannel {
        let Some(deadline) = self.command_deadline else {
            return remote_command::unbounded_channel(command);
        };
        remote_command::wrapper_channel(command, deadline)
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
        env: &impl Env,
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
        env: &impl Env,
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
    /// The remote shell is one command string, so it shares the option set
    /// `ssh` itself receives rather than growing a second copy of it; the
    /// identity flag is therefore expanded here exactly as it is for `ssh`.
    ///
    /// # Errors
    ///
    /// Returns [`SyncError::HomeUnavailable`] for the same reason as
    /// [`Syncer::common_ssh_options`], because this delegates to it.
    pub(super) fn build_remote_shell(
        &self,
        port: u16,
        env: &impl Env,
    ) -> Result<String, SyncError> {
        let mut parts = vec![rsync_quote(&self.config.ssh_bin)];
        parts.extend(
            self.common_ssh_options(port, env)?
                .into_iter()
                .map(|arg| rsync_quote(&arg.to_string_lossy())),
        );
        Ok(parts.join(" "))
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

/// Quotes one `--rsh` token using rsync's own parsing rules.
///
/// rsync separates tokens on spaces and honours single and double quotes, but
/// not backslash escapes. Shell escaping would therefore turn an apostrophe
/// into `'\''`, which rsync hands to ssh literally. A single-quoted token with
/// each embedded quote doubled keeps every byte intact.
fn rsync_quote(token: &str) -> String { format!("'{}'", token.replace('\'', "''")) }
