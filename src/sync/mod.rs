//! Git-aware rsync synchronization and remote command execution applying
//! `.gitignore` filters and wrapping SSH commands while preserving remote
//! exit codes.

use camino::Utf8Path;
use mockable::{DefaultEnv, Env};

use crate::backend::InstanceNetworking;

mod arguments;
mod config;
mod mount_outcome;
mod readiness;
mod registry;
mod remote_command;
mod ssh;
mod types;
mod util;
mod workspace;

pub use camino::Utf8PathBuf;
pub use config::{
    DEFAULT_REMOTE_PATH,
    DEFAULT_VOLUME_MOUNT_PATH,
    SshAccessSetting,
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
pub use registry::kill_active_children;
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
pub use workspace::WorkspaceSource;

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
    /// # Parameters
    /// - `config`: the sync configuration returned by
    ///   [`crate::ssh_access::PreparedAccess::config`]; in `ephemeral` mode it carries the
    ///   generated private key path and enables `ssh_identities_only`.
    /// - `runner`: the command runner used for every rsync and ssh call.
    ///
    /// # Returns
    /// A syncer ready to synchronize and run remote commands with the derived
    /// configuration, including the isolated ephemeral identity.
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
    /// reports [`crate::ssh_access::SshAccessMode::ProjectKey`], while one
    /// configured with `MRIYA_SYNC_SSH_ACCESS=ephemeral` reports
    /// [`crate::ssh_access::SshAccessMode::Ephemeral`].
    ///
    /// # Returns
    /// The configured [`crate::ssh_access::SshAccessMode`], which also selects
    /// whether SSH and
    /// rsync ignore OpenSSH configuration for ephemeral identity isolation.
    #[must_use]
    pub const fn ssh_access(&self) -> crate::ssh_access::SshAccessMode {
        self.config.ssh_access.mode()
    }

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
}

#[cfg(test)]
mod tests;
