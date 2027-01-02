//! SSH and rsync argument construction shared by direct SSH and rsync.
//!
//! Keeping the option builder in its own module keeps the scheduler and the
//! command construction independently readable while both remain part of the
//! [`crate::sync::Syncer`] implementation.

use std::ffi::OsString;

use camino::Utf8Path;
use mockable::Env;

use super::{SshAccessSetting, SyncDestination, SyncError, Syncer, util};
use crate::{
    backend::InstanceNetworking,
    sync::{CommandRunner, expand_tilde_with_home, home_from_env, remote_command},
};

impl<R: CommandRunner> Syncer<R> {
    /// Builds the rsync argument list for one transfer.
    pub(super) fn build_rsync_args(
        &self,
        source: &Utf8Path,
        destination: &SyncDestination,
        env: &(impl Env + ?Sized),
    ) -> Result<Vec<OsString>, SyncError> {
        if !source.is_dir() {
            return Err(SyncError::MissingSource {
                path: source.to_path_buf(),
            });
        }

        let mut args = vec![
            OsString::from("-az"),
            OsString::from("--delete"),
            OsString::from("--filter=:- .gitignore"),
            OsString::from("--exclude"),
            OsString::from(".git/"),
        ];

        // `--` must follow every option and option value: an earlier
        // terminator would make rsync read the remaining flags as operands.
        // It must also immediately precede the paths, because a source or
        // destination that begins with `-` would otherwise be parsed as an
        // option.
        match destination {
            SyncDestination::Remote {
                user,
                host,
                port,
                path,
            } => {
                let remote_shell = self.build_remote_shell(*port, env)?;
                args.push(OsString::from("--rsh"));
                args.push(OsString::from(remote_shell));
                args.push(OsString::from("--"));
                args.push(OsString::from(format!("{source}/")));
                args.push(OsString::from(format!("{user}@{host}:{path}")));
            }
            SyncDestination::Local { path } => {
                args.push(OsString::from("--"));
                args.push(OsString::from(format!("{source}/")));
                args.push(OsString::from(path));
            }
        }

        Ok(args)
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

        let is_ephemeral = self.config.ssh_access == SshAccessSetting::Ephemeral;

        if let Some(ref identity_file) = self.config.ssh_identity_file {
            let home =
                home_from_env(env, identity_file).map_err(|source| SyncError::HomeUnavailable {
                    path: identity_file.clone(),
                    source,
                })?;
            let expanded = expand_tilde_with_home(identity_file, home.as_deref());
            args.push(OsString::from("-i"));
            args.push(OsString::from(expanded));
        } else if is_ephemeral {
            // A prepared ephemeral configuration always carries the generated
            // key; if a caller constructed one without it, refuse the default
            // identities too rather than silently offering them.
            args.push(OsString::from("-o"));
            args.push(OsString::from("IdentityFile=none"));
        }

        if is_ephemeral {
            // `IdentitiesOnly=yes` excludes agent identities it was not told
            // about, but it still offers every `IdentityFile` an OpenSSH
            // configuration names, and `-i` appends to the default identities.
            // An ephemeral run must present only the generated key, so ignore
            // configuration files entirely. OpenSSH documents `none` as the
            // value that reads no configuration. The option is placed after
            // `-i` because `-F` selects the configuration file while options
            // are still being collected, and a later `-i` re-enables the
            // default identity list.
            args.push(OsString::from("-F"));
            args.push(OsString::from("none"));
        }

        if self.config.ssh_batch_mode {
            args.push(OsString::from("-o"));
            args.push(OsString::from("BatchMode=yes"));
        }

        if self.config.ssh_identities_only {
            args.push(OsString::from("-o"));
            args.push(OsString::from("IdentitiesOnly=yes"));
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
    /// Every token is encoded with rsync's own remote-shell quoting rather
    /// than joined with bare spaces. Joining raw tokens let a configured path
    /// containing a space, or option syntax such as `-o ProxyCommand=...`,
    /// split into extra arguments to the transport. That is CWE-88 argument
    /// injection, reported as finding `3d77f6d0-63ec-4c78-a288-f4a0e6ecdd01`
    /// in issue #189. The direct SSH path already passes each option as its
    /// own argument, so both paths deliver the same argv after decoding.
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
        Ok(util::encode_remote_shell(&tokens))
    }

    /// Wraps `remote_command` in the configured shell invocation.
    pub(super) fn build_remote_command(&self, remote_command: &str) -> String {
        remote_command::build_remote_command(&self.config, remote_command)
    }
}
