//! Git-aware rsync synchronization and remote command execution applying
//! `.gitignore` filters and wrapping SSH commands while preserving remote
//! exit codes.

use std::{ffi::OsString, sync::Arc};

use camino::Utf8Path;
use mockable::{DefaultEnv, Env};

use crate::backend::InstanceNetworking;

mod collect;
mod collect_operand;
mod config;
mod mount_outcome;
mod readiness;
mod registry;
mod remote_command;
mod ssh;
mod ssh_config;
mod types;
mod util;
mod workspace;

pub use camino::Utf8PathBuf;
pub use collect::{
    COLLECTION_COMMAND_TIMEOUT_SECONDS,
    COLLECTION_CONNECT_TIMEOUT_SECONDS,
    COLLECTION_IO_TIMEOUT_SECONDS,
};
pub(crate) use collect::{CollectionWorkspaceCommand, FetchContext};
pub use config::{
    DEFAULT_REMOTE_PATH,
    DEFAULT_VOLUME_MOUNT_PATH,
    SyncConfig,
    SyncConfigLoadError,
    SyncError,
};
pub(crate) use mount_outcome::CacheMountOutcome;
pub use readiness::{
    DEFAULT_SSH_READINESS_INTERVAL,
    DEFAULT_SSH_READINESS_TIMEOUT,
    SshReadinessError,
    SshReadinessPolicy,
    SshReadinessTimeout,
};
pub use registry::kill_active_children;
pub(crate) use remote_command::mount_cache_command;
pub use remote_command::{CACHE_SUBDIRECTORIES, create_cache_directories_command};
pub use ssh::{BoundedRemoteCommand, SSH_KEEPALIVE_COUNT_MAX, SSH_KEEPALIVE_INTERVAL_SECONDS};
pub use types::{
    CommandOutput,
    CommandRunner,
    DEFAULT_CAPTURE_LIMIT,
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
pub use workspace::WorkspaceSource;

/// Orchestrates rsync plus remote execution.
#[derive(Clone, Debug)]
pub struct Syncer<R: CommandRunner> {
    /// Values controlling the binary paths and rsync options.
    config: SyncConfig,
    /// Process runner used for every rsync and ssh invocation.
    runner: R,
    /// Generated OpenSSH config that gives keepalive defaults without
    /// overriding the user's own configuration.
    ssh_config: Arc<ssh_config::SshConfigFile>,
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
    /// A private OpenSSH configuration tree is generated for the syncer so
    /// keepalive defaults yield to the user's account configuration; it
    /// includes `%d/.ssh/config` and a rewritten system copy, and is removed
    /// when the last clone drops.
    ///
    /// # Errors
    ///
    /// Returns [`SyncError::InvalidConfig`] when configuration validation
    /// fails, or [`SyncError::SshConfigUnavailable`] when the generated SSH
    /// configuration file cannot be created.
    pub fn new(config: SyncConfig, runner: R) -> Result<Self, SyncError> {
        config.validate()?;
        let ssh_config = ssh_config::SshConfigFile::create().map_err(|error| {
            SyncError::SshConfigUnavailable {
                message: error.to_string(),
            }
        })?;
        Ok(Self {
            config,
            runner,
            ssh_config: Arc::new(ssh_config),
        })
    }

    /// Returns a reference to the underlying configuration.
    #[must_use]
    pub const fn config(&self) -> &SyncConfig { &self.config }

    /// Returns the generated OpenSSH configuration file passed with `-F`.
    ///
    /// The tree includes `%d/.ssh/config` and a rewritten system copy before
    /// a `Host *` fallback carrying keepalive defaults, so user settings win
    /// and relative system includes keep their base; it is removed on drop.
    #[must_use]
    pub fn ssh_config_path(&self) -> &Utf8Path { self.ssh_config.path() }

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

    /// Copies a workspace reference, reading `HOME` from `env` for the `--rsh`
    /// identity.
    ///
    /// The run domain carries only the domain-neutral [`WorkspaceSource`]; this
    /// adapter edge resolves it to the path rsync receives.
    ///
    /// # Errors
    ///
    /// Returns the same failures as [`Syncer::sync`].
    pub fn sync_workspace_with_env(
        &self,
        source: WorkspaceSource<'_>,
        destination: &SyncDestination,
        env: &(impl Env + ?Sized),
    ) -> Result<(), SyncError> {
        self.sync_with_env(source.as_path(), destination, env)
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

        Err(SyncError::command_failure(
            &self.config.rsync_bin,
            output.code,
            output.stderr,
        ))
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

    /// Executes `remote_command` over SSH, requiring exit status zero.
    ///
    /// [`Syncer::run_remote_raw_with_env`] reports a non-zero exit as a
    /// completed call so its caller can inspect the status. A caller for which
    /// the command's success is a precondition, such as a workload hook, gets
    /// one [`SyncError`] for both transport failures and a non-zero exit, so
    /// the status classification stays in the sync adapter and the domain
    /// never names a transport error type.
    ///
    /// # Errors
    ///
    /// Returns the same failures as [`Syncer::run_remote_raw_with_env`], plus
    /// [`SyncError::CommandFailure`] when the remote command ran and exited
    /// with any status other than zero.
    ///
    /// # Security
    ///
    /// `remote_command` is passed verbatim to the SSH client. Ensure any
    /// caller-provided arguments are validated or quoted upstream.
    pub(crate) fn run_remote_raw_checked_with_env(
        &self,
        networking: &InstanceNetworking,
        remote_command: &str,
        env: &(impl Env + ?Sized),
    ) -> Result<RemoteCommandOutput, SyncError> {
        let output = self.run_remote_raw_with_env(networking, remote_command, env)?;
        if output.exit_code == Some(0) {
            return Ok(output);
        }
        Err(SyncError::command_failure(
            &self.config.ssh_bin,
            output.exit_code,
            output.stderr,
        ))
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
        self.build_remote_shell_with_extra(port, &[], env)
    }

    /// Builds the `--rsh` value from the shared options plus `extra` tokens.
    ///
    /// The extra tokens are appended after the shared options, so an option
    /// they carry is still delivered as its own argument after the configured
    /// ones. Collection uses this to add a `ConnectTimeout` without changing
    /// the forward workspace sync's remote shell.
    ///
    /// # Errors
    ///
    /// Returns [`SyncError::HomeUnavailable`] for the same reason as
    /// [`Syncer::common_ssh_options`], because this delegates to it.
    pub(super) fn build_remote_shell_with_extra(
        &self,
        port: u16,
        extra: &[String],
        env: &(impl Env + ?Sized),
    ) -> Result<String, SyncError> {
        let mut tokens = vec![self.config.ssh_bin.clone()];
        tokens.extend(
            self.common_ssh_options(port, env)?
                .iter()
                .map(|arg| arg.to_string_lossy().into_owned()),
        );
        tokens.extend(extra.iter().cloned());
        Ok(util::encode_remote_shell(&tokens))
    }

    /// Wraps `remote_command` in the configured shell invocation.
    fn build_remote_command(&self, remote_command: &str) -> String {
        remote_command::build_remote_command(&self.config, remote_command)
    }
}

#[cfg(test)]
mod tests;
