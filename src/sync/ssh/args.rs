//! SSH and rsync transport argument construction.

use std::ffi::OsString;

use mockable::Env;

use super::Syncer;
use crate::{
    backend::InstanceNetworking,
    sync::{
        CommandRunner,
        SyncError,
        remote_command,
        util::{encode_remote_shell, expand_tilde_with_home, home_from_env},
    },
};

impl<R: CommandRunner> Syncer<R> {
    /// Builds the `ssh` argument list for one remote command.
    ///
    /// # Errors
    ///
    /// Returns [`SyncError::HomeUnavailable`] when the configured identity
    /// file starts with `~/` and `HOME` cannot be decoded, because
    /// `ssh` would otherwise be handed the literal path `~/…` and fail for a
    /// reason the user cannot act on.
    pub(in crate::sync) fn build_ssh_args(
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
    pub(in crate::sync) fn common_ssh_options(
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
    pub(in crate::sync) fn build_remote_shell(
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
    pub(in crate::sync) fn build_remote_command(&self, remote_command: &str) -> String {
        remote_command::build_remote_command_with_env(
            &self.config,
            self.source_environment.as_ref(),
            remote_command,
        )
    }
}
