//! Git-aware rsync synchronization and remote command execution applying
//! `.gitignore` filters and wrapping SSH commands while preserving remote
//! exit codes.

use std::ffi::OsString;

use camino::Utf8Path;
use mockable::{DefaultEnv, Env};

use crate::backend::InstanceNetworking;

mod cache_sync;
mod config;
mod guest;
mod init_guest;
mod readiness;
mod remote_command;
mod ssh;
mod types;
mod util;

pub use camino::Utf8PathBuf;
pub use config::{
    DEFAULT_REMOTE_PATH,
    DEFAULT_VOLUME_MOUNT_PATH,
    SyncConfig,
    SyncConfigLoadError,
    SyncError,
};
pub use readiness::{
    DEFAULT_SSH_READINESS_INTERVAL,
    DEFAULT_SSH_READINESS_TIMEOUT,
    SshReadinessError,
    SshReadinessPolicy,
    SshReadinessTimeout,
};
pub(crate) use remote_command::normalize_guest_path;
pub use remote_command::{CACHE_SUBDIRECTORIES, CacheRouting, create_cache_directories_command};
pub use ssh::{BoundedRemoteCommand, CachedRemoteCommand};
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

/// Whether a transfer must protect a mounted cache volume.
///
/// Selects the rsync policy: an attached cache is excluded from `--delete`
/// and a workspace at or inside its mount is refused, while an unprotected
/// transfer leaves any project directory below the mount path alone.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CacheProtection {
    /// No cache is attached; the workspace transfers as-is.
    Unprotected,
    /// A verified cache is mounted and must survive the transfer.
    Attached,
}

impl CacheProtection {
    /// Builds the rsync state this protection selects for `env`.
    ///
    /// [`CacheProtection::Attached`] excludes the verified mount from
    /// rsync's `--delete`.
    const fn state<E: Env + ?Sized>(self, env: &E) -> cache_sync::SyncState<'_, E> {
        match self {
            Self::Unprotected => cache_sync::SyncState::without_cache(env),
            Self::Attached => cache_sync::SyncState::with_cache(env),
        }
    }
}

/// How one transfer reads its environment and protects a cache.
///
/// Grouped so [`Syncer::sync_with_env`] stays within the repository's
/// argument budget while every transfer still names both choices explicitly.
#[derive(Clone, Copy, Debug)]
pub struct TransferPolicy<'a, E: Env + ?Sized> {
    /// Environment used to expand a `~/` SSH identity.
    pub env: &'a E,
    /// Cache protection for this transfer.
    pub cache: CacheProtection,
}

impl<'a, E: Env + ?Sized> TransferPolicy<'a, E> {
    /// Builds the policy for `env` with `cache` protection.
    ///
    /// For example, `TransferPolicy::new(&mock_env, CacheProtection::Attached)`
    /// protects a verified mount while expanding `~/` through `mock_env`.
    ///
    /// # Parameters
    ///
    /// - `env`: environment used to expand a `~/` SSH identity.
    /// - `cache`: cache protection for this transfer.
    ///
    /// # Returns
    ///
    /// A policy holding `env` and `cache` for [`Syncer::sync_with_env`].
    pub const fn new(env: &'a E, cache: CacheProtection) -> Self { Self { env, cache } }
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
    /// fails, and [`SyncError::MountPathLineBreak`] when the mount path carries
    /// a newline or carriage return, because the status protocol carries the
    /// path on one line. Paths containing spaces remain valid.
    pub fn new(config: SyncConfig, runner: R) -> Result<Self, SyncError> {
        config.validate()?;
        Ok(Self { config, runner })
    }

    /// Returns a reference to the underlying configuration.
    #[must_use]
    pub const fn config(&self) -> &SyncConfig { &self.config }

    /// Returns a syncer with the same configuration and a different runner.
    ///
    /// A cleanup path uses this to install a runner with a different deadline.
    #[must_use]
    pub(crate) fn with_runner<R2: CommandRunner>(&self, runner: R2) -> Syncer<R2> {
        Syncer {
            config: self.config.clone(),
            runner,
        }
    }

    /// Runs git-aware rsync from `source` to the chosen destination.
    ///
    /// This is the generic transfer path: no cache is assumed to be attached,
    /// so a project directory below the configured mount path transfers
    /// normally. A run that verified an attached cache calls
    /// [`Syncer::sync_with_env`] with a [`TransferPolicy`] naming
    /// [`CacheProtection::Attached`] instead, which protects the mount from
    /// `--delete`.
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
        self.sync_with_env(
            source,
            destination,
            &TransferPolicy::new(&DefaultEnv, CacheProtection::Unprotected),
        )
    }

    /// Copies the workspace, reading `HOME` from the policy's environment for
    /// the `--rsh` identity.
    ///
    /// With [`CacheProtection::Attached`] the caller must have verified that
    /// the cache is mounted: the mount is excluded from the transfer so
    /// rsync's `--delete` cannot remove cache entries, and a workspace that is
    /// the mount or sits inside it is refused. With
    /// [`CacheProtection::Unprotected`] a project directory below the mount
    /// path transfers normally.
    ///
    /// # Parameters
    ///
    /// - `source`: local workspace transferred to the guest.
    /// - `destination`: remote or local transfer target.
    /// - `policy`: environment and cache protection for this transfer.
    ///
    /// # Returns
    ///
    /// `Ok(())` once rsync completes successfully.
    ///
    /// # Errors
    ///
    /// Returns the same failures as [`Syncer::sync`], and
    /// [`SyncError::WorkspaceInsideCache`] when the cache is attached and the
    /// destination is at or below the cache mount.
    pub fn sync_with_env<E: Env + ?Sized>(
        &self,
        source: &Utf8Path,
        destination: &SyncDestination,
        policy: &TransferPolicy<'_, E>,
    ) -> Result<(), SyncError> {
        self.sync_with_state(source, destination, &policy.cache.state(policy.env))
    }

    /// Performs a sync followed by execution of `remote_command` via SSH.
    ///
    /// The sync uses the generic no-cache path. A caller with a verified cache
    /// calls [`Syncer::sync_with_env`] with a [`TransferPolicy`] naming
    /// [`CacheProtection::Attached`] itself before running the command.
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
        let remote_cmd_wrapped =
            self.build_remote_command(remote_command, &CacheRouting::Unconfigured);
        self.run_remote_raw_with_env(networking, &remote_cmd_wrapped, env)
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

        // Bound an unresponsive peer: a dead session is noticed within three
        // keepalive intervals instead of hanging the readiness or cloud-init
        // probe past its deadline.
        for option in [
            String::from("ConnectTimeout=15"),
            String::from("ServerAliveInterval=15"),
            String::from("ServerAliveCountMax=3"),
        ] {
            args.push(OsString::from("-o"));
            args.push(OsString::from(option));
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

    /// Wraps `remote_command` in the configured shell invocation with a fresh
    /// per-invocation guard token, for either cache routing.
    fn build_remote_command(&self, remote_command: &str, routing: &CacheRouting) -> String {
        self.build_remote_command_with_token(
            remote_command,
            routing,
            &remote_command::generate_guard_token(),
        )
    }

    /// Wraps `remote_command` with `guard_token`, so the caller that classifies
    /// the output binds it to the same token the command embeds.
    fn build_remote_command_with_token(
        &self,
        remote_command: &str,
        routing: &CacheRouting,
        guard_token: &guest::GuardToken,
    ) -> String {
        remote_command::build_remote_command(&self.config, remote_command, routing, guard_token)
    }
}

#[cfg(test)]
mod tests;
