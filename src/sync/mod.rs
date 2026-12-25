//! Git-aware rsync synchronization and remote command execution applying
//! `.gitignore` filters and wrapping SSH commands while preserving remote
//! exit codes.

use std::ffi::OsString;

use camino::Utf8Path;
use mockable::{DefaultEnv, Env};

use crate::backend::InstanceNetworking;

mod config;
mod mount_outcome;
mod readiness;
mod remote_command;
mod ssh;
mod types;
mod util;

pub use camino::Utf8PathBuf;
pub use config::{
    DEFAULT_REMOTE_PATH,
    DEFAULT_VOLUME_MOUNT_PATH,
    SshAccessMode,
    SyncConfig,
    SyncConfigLoadError,
    SyncError,
};
pub(crate) use mount_outcome::CacheMountOutcome;
pub use readiness::{
    DEFAULT_SSH_READINESS_INTERVAL,
    DEFAULT_SSH_READINESS_TIMEOUT,
    ProbeFailureKind,
    SshReadinessError,
    SshReadinessPolicy,
    SshReadinessTimeout,
    classify_probe,
};
pub(crate) use remote_command::mount_cache_command;
pub use remote_command::{CACHE_SUBDIRECTORIES, create_cache_directories_command};
pub use ssh::BoundedRemoteCommand;
pub use types::{
    CommandOutput,
    CommandRunner,
    DeadlineCommandRunner,
    ProcessCommandRunner,
    RemoteCommandOutput,
    StreamingCommandRunner,
    SyncDestination,
};
pub use util::{
    HomeUnavailable,
    expand_tilde,
    expand_tilde_with_env,
    expand_tilde_with_home,
    home_from_env,
};

/// Orchestrates rsync plus remote execution.
#[derive(Clone, Debug)]
pub struct Syncer<R: CommandRunner> {
    /// Values controlling the binary paths and rsync options.
    config: SyncConfig,
    /// Process runner used for every rsync and ssh invocation.
    runner: R,
}

impl Syncer<ProcessCommandRunner> {
    /// Convenience constructor that wires the real process runner.
    ///
    /// # Errors
    ///
    /// Returns [`SyncError::InvalidConfig`] when validation fails.
    pub fn with_process_runner(config: SyncConfig) -> Result<Self, SyncError> {
        Self::new(config, ProcessCommandRunner)
    }
}

impl<R: CommandRunner> Syncer<R> {
    /// Creates a new syncer using the provided runner and configuration.
    ///
    /// # Errors
    ///
    /// Returns [`SyncError::InvalidConfig`] when configuration validation
    /// fails.
    pub fn new(config: SyncConfig, runner: R) -> Result<Self, SyncError> {
        config.validate()?;
        Ok(Self { config, runner })
    }

    /// Creates a syncer from a configuration derived by SSH access preparation.
    ///
    /// The ephemeral preparation sets `ssh_identity_file` to the generated
    /// key while `ssh_access` stays `ephemeral`, which [`Syncer::new`] refuses
    /// as a user configuration. This constructor validates every other field
    /// and accepts the derived identity.
    ///
    /// # Errors
    ///
    /// Returns [`SyncError::InvalidConfig`] when a required field is empty.
    pub fn from_prepared(config: SyncConfig, runner: R) -> Result<Self, SyncError> {
        config.validate_prepared()?;
        Ok(Self { config, runner })
    }

    /// Returns a reference to the underlying configuration.
    #[must_use]
    pub const fn config(&self) -> &SyncConfig { &self.config }

    /// Returns the SSH access mode this syncer authenticates with.
    ///
    /// The orchestrators read it to decide whether the pre-allocation project-key
    /// gate applies. For example, a syncer built from the default configuration
    /// reports [`SshAccessMode::ProjectKey`], while one configured with
    /// `MRIYA_SYNC_SSH_ACCESS=ephemeral` reports [`SshAccessMode::Ephemeral`].
    #[must_use]
    pub const fn ssh_access(&self) -> SshAccessMode { self.config.ssh_access }

    /// Runs git-aware rsync from `source` to the chosen destination.
    ///
    /// Both paths are passed to rsync as operands after a standalone `--`
    /// terminator, so a directory whose name begins with `-` is treated as a
    /// path rather than as an option. The terminator does not change how rsync
    /// interprets a colon in an operand: a local path containing `:` may still
    /// be read as `host:path`.
    ///
    /// # Errors
    ///
    /// Returns [`SyncError::MissingSource`] when the source directory is
    /// absent, or [`SyncError::CommandFailure`] if `rsync` returns a non-zero
    /// exit code.
    pub fn sync(&self, source: &Utf8Path, destination: &SyncDestination) -> Result<(), SyncError> {
        self.sync_with_env(source, destination, &DefaultEnv)
    }

    /// Copies the workspace, reading `HOME` from `env` for the `--rsh` identity.
    ///
    /// # Errors
    ///
    /// Returns the same failures as [`Syncer::sync`].
    pub fn sync_with_env(
        &self,
        source: &Utf8Path,
        destination: &SyncDestination,
        env: &(impl Env + ?Sized),
    ) -> Result<(), SyncError> {
        let args = self.build_rsync_args(source, destination, env)?;
        let output = self.runner.run(&self.config.rsync_bin, &args)?;
        if output.is_success() {
            return Ok(());
        }

        let status_text = output
            .code
            .map_or_else(|| String::from("unknown"), |code| code.to_string());
        Err(SyncError::CommandFailure {
            program: self.config.rsync_bin.clone(),
            status: output.code,
            status_text,
            stderr: output.stderr,
        })
    }

    /// Performs a sync followed by execution of `remote_command` via SSH.
    ///
    /// # Errors
    ///
    /// Returns any error from [`Syncer::sync`] or [`Syncer::run_remote`].
    ///
    /// # Security
    ///
    /// `remote_command` is passed verbatim to the SSH client after the working
    /// directory prefix; callers must ensure any untrusted input is sanitized
    /// before invoking this method.
    pub fn sync_and_run(
        &self,
        source: &Utf8Path,
        networking: &InstanceNetworking,
        remote_command: &str,
    ) -> Result<RemoteCommandOutput, SyncError> {
        let destination = self.config.remote_destination(networking);
        self.sync(source, &destination)?;
        self.run_remote(networking, remote_command)
    }

    /// Builds a sync destination using the configured SSH settings.
    #[must_use]
    pub fn destination_for(&self, networking: &InstanceNetworking) -> SyncDestination {
        self.config.remote_destination(networking)
    }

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
        let remote_cmd_wrapped = self.build_remote_command(remote_command);
        self.run_remote_raw_with_env(networking, &remote_cmd_wrapped, env)
    }

    /// Builds the rsync argument list for one transfer.
    fn build_rsync_args(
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
    fn build_ssh_args(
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
    fn common_ssh_options(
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
    fn build_remote_shell(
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
    fn build_remote_command(&self, remote_command: &str) -> String {
        remote_command::build_remote_command(&self.config, remote_command)
    }
}

#[cfg(test)]
mod tests;
