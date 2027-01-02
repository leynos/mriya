//! Synchronization configuration structures and validation.
//!
//! This module defines [`SyncConfig`] for SSH and rsync settings, along with
//! associated error types. Configuration is loaded via `ortho-config` which
//! merges defaults, configuration files, and environment variables.

use std::fmt;

use camino::Utf8PathBuf;
use ortho_config::OrthoConfig;
use serde::{Deserialize, Serialize};
use thiserror::Error;

use super::types::SyncDestination;
use crate::{backend::InstanceNetworking, config_diagnostics::render_without_cli_routes};

/// Default remote working directory used for rsync.
pub const DEFAULT_REMOTE_PATH: &str = "/home/ubuntu/project";

/// Default mount path for the persistent cache volume.
pub const DEFAULT_VOLUME_MOUNT_PATH: &str = "/mriya";

/// Configuration spelling of the SSH access route.
///
/// The serialized values live here, with the configuration layer, while the
/// domain vocabulary is [`crate::ssh_access::SshAccessMode`]. Mapping happens
/// at the configuration boundary so the domain type carries no serde derives.
///
/// # Examples
///
/// ```
/// use mriya::{ssh_access::SshAccessMode, sync::SshAccessSetting};
///
/// assert_eq!(SshAccessSetting::default(), SshAccessSetting::ProjectKey);
/// assert_eq!(SshAccessSetting::Ephemeral.mode(), SshAccessMode::Ephemeral);
/// assert_eq!(
///     serde_json::from_str::<SshAccessSetting>("\"project-key\"").expect("valid mode"),
///     SshAccessSetting::ProjectKey
/// );
/// ```
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum SshAccessSetting {
    /// Authenticate with a project-registered SSH key and the matching local
    /// key or agent.
    #[default]
    ProjectKey,
    /// Generate a per-invocation Ed25519 key and install it through
    /// cloud-init.
    Ephemeral,
    /// The operator installs keys another way.
    External,
}

impl SshAccessSetting {
    /// Returns the configuration spelling of the setting.
    ///
    /// For example, [`SshAccessSetting::ProjectKey`] renders as `project-key`.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::ProjectKey => "project-key",
            Self::Ephemeral => "ephemeral",
            Self::External => "external",
        }
    }

    /// Returns the domain access mode this setting selects.
    ///
    /// For example, `Ephemeral` maps to
    /// [`crate::ssh_access::SshAccessMode::Ephemeral`].
    #[must_use]
    pub const fn mode(self) -> crate::ssh_access::SshAccessMode {
        match self {
            Self::ProjectKey => crate::ssh_access::SshAccessMode::ProjectKey,
            Self::Ephemeral => crate::ssh_access::SshAccessMode::Ephemeral,
            Self::External => crate::ssh_access::SshAccessMode::External,
        }
    }
}

impl From<SshAccessSetting> for crate::ssh_access::SshAccessMode {
    fn from(setting: SshAccessSetting) -> Self { setting.mode() }
}

impl From<crate::ssh_access::SshAccessMode> for SshAccessSetting {
    fn from(mode: crate::ssh_access::SshAccessMode) -> Self {
        match mode {
            crate::ssh_access::SshAccessMode::ProjectKey => Self::ProjectKey,
            crate::ssh_access::SshAccessMode::Ephemeral => Self::Ephemeral,
            crate::ssh_access::SshAccessMode::External => Self::External,
        }
    }
}

impl fmt::Display for SshAccessSetting {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.as_str())
    }
}

/// Synchronization and SSH settings loaded via `ortho-config`.
#[derive(Clone, Debug, Deserialize, OrthoConfig, PartialEq, Eq)]
#[ortho_config(
    prefix = "MRIYA_SYNC",
    discovery(
        app_name = "mriya",
        env_var = "MRIYA_CONFIG_PATH",
        config_file_name = "mriya.toml",
        dotfile_name = ".mriya.toml",
        project_file_name = "mriya.toml"
    )
)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "configuration struct with user-facing toggle settings that are naturally expressed as booleans"
)]
pub struct SyncConfig {
    /// Path to the `rsync` executable.
    #[ortho_config(default = "rsync".to_owned())]
    pub rsync_bin: String,
    /// Path to the `ssh` executable.
    #[ortho_config(default = "ssh".to_owned())]
    pub ssh_bin: String,
    /// Remote user to connect as.
    #[ortho_config(default = "root".to_owned())]
    pub ssh_user: String,
    /// Remote path to receive the repository contents.
    #[ortho_config(default = DEFAULT_REMOTE_PATH.to_owned())]
    pub remote_path: String,
    /// Whether to force batch mode for SSH to avoid password prompts.
    #[ortho_config(default = true)]
    pub ssh_batch_mode: bool,
    /// Whether to enforce host key checking; defaults to disabling to smooth
    /// ephemeral hosts.
    #[ortho_config(default = false)]
    pub ssh_strict_host_key_checking: bool,
    /// Known hosts file override; defaults to `/dev/null` for ephemeral hosts.
    #[ortho_config(default = "/dev/null".to_owned())]
    pub ssh_known_hosts_file: String,
    /// Path to the SSH private key file for remote authentication. Supports
    /// tilde expansion (`~/.ssh/id_ed25519`). Optional; when not provided, SSH
    /// falls back to default key locations (`~/.ssh/id_rsa`, `~/.ssh/id_ed25519`,
    /// etc.). Validation rejects empty or whitespace-only values.
    pub ssh_identity_file: Option<String>,
    /// Mount path for the persistent cache volume on the remote instance.
    #[ortho_config(default = DEFAULT_VOLUME_MOUNT_PATH.to_owned())]
    pub volume_mount_path: String,
    /// Whether to route common language build caches to the mounted cache
    /// volume when it is available.
    #[ortho_config(default = true)]
    pub route_build_caches: bool,
    /// Whether to create cache subdirectories on the mounted volume after
    /// mounting. Defaults to true so toolchains can write immediately.
    #[ortho_config(default = true)]
    pub create_cache_directories: bool,
    /// How Mriya establishes SSH access to the instance.
    ///
    /// Loaded from `MRIYA_SYNC_SSH_ACCESS` or the root-level `ssh_access` key.
    /// `project-key` lists the project's enabled keys before allocation,
    /// `ephemeral` generates and installs a per-invocation key, and `external`
    /// skips the listing because the operator installs keys another way.
    #[ortho_config(skip_cli, default = SshAccessSetting::ProjectKey)]
    pub ssh_access: SshAccessSetting,
    /// Whether SSH is told to present only the configured identity.
    ///
    /// Mriya sets this for the ephemeral mode so agent keys cannot exhaust
    /// `MaxAuthTries`; it stays false by default to preserve the default
    /// argument list.
    #[ortho_config(default = false)]
    pub ssh_identities_only: bool,
}

/// Errors raised when loading the sync configuration from layered sources.
#[derive(Debug, Error, Eq, PartialEq)]
pub enum SyncConfigLoadError {
    /// Indicates that parsing or merging configuration layers failed.
    #[error("sync configuration parsing failed: {0}")]
    Parse(String),
}

impl SyncConfig {
    /// Ensures configuration values are present after trimming whitespace.
    ///
    /// # Errors
    ///
    /// Returns [`SyncError::InvalidConfig`] when any required field is empty,
    /// and [`SyncError::SshAccessConflict`] when `ssh_access = ephemeral` is
    /// combined with `ssh_identity_file`.
    pub fn validate(&self) -> Result<(), SyncError> {
        self.validate_fields()?;
        if self.ssh_access == SshAccessSetting::Ephemeral && self.ssh_identity_file.is_some() {
            return Err(SyncError::SshAccessConflict);
        }
        Ok(())
    }

    /// Validates a configuration derived by Mriya's SSH access preparation.
    ///
    /// The preparation step sets `ssh_identity_file` to the generated key for
    /// `ssh_access = ephemeral`; that combination is intentional and only the
    /// user-configured combination is refused by [`SyncConfig::validate`].
    /// Every other field is checked exactly as [`SyncConfig::validate`] checks
    /// it, so a derived configuration cannot carry an empty required value.
    ///
    /// # Errors
    ///
    /// Returns [`SyncError::InvalidConfig`] when any required field is empty.
    pub fn validate_prepared(&self) -> Result<(), SyncError> { self.validate_fields() }

    /// Checks the required fields and the optional identity value.
    fn validate_fields(&self) -> Result<(), SyncError> {
        Self::require_value(&self.rsync_bin, "rsync_bin")?;
        Self::require_value(&self.ssh_bin, "ssh_bin")?;
        Self::require_value(&self.ssh_user, "ssh_user")?;
        Self::require_value(&self.remote_path, "remote_path")?;
        Self::require_optional_value(self.ssh_identity_file.as_deref(), "ssh_identity_file")?;
        Self::require_value(&self.volume_mount_path, "volume_mount_path")?;
        Ok(())
    }

    /// Accepts an absent value, but rejects a present one that is blank, so a
    /// blank override cannot silently replace a default.
    fn require_optional_value(value: Option<&str>, field: &str) -> Result<(), SyncError> {
        match value {
            None => Ok(()), // Not configured; SSH uses defaults
            Some(v) if !v.trim().is_empty() => Ok(()),
            Some(_) => Err(SyncError::InvalidConfig {
                field: field.to_owned(),
            }),
        }
    }

    /// Loads configuration using defaults, configuration files, and
    /// environment variables. CLI overrides are parsed from the provided
    /// iterator.
    ///
    /// # Errors
    ///
    /// Returns [`SyncConfigLoadError::Parse`] when merging sources fails.
    pub fn load_without_cli_args() -> Result<Self, SyncConfigLoadError> {
        Self::load_from_iter([std::ffi::OsString::from("mriya")])
            .map_err(|err| SyncConfigLoadError::Parse(render_without_cli_routes(&err)))
    }

    /// Loads configuration using the default argument iterator.
    ///
    /// # Errors
    ///
    /// Returns [`SyncConfigLoadError::Parse`] when merging sources fails.
    pub fn load_from_sources() -> Result<Self, SyncConfigLoadError> {
        Self::load().map_err(|err| SyncConfigLoadError::Parse(err.to_string()))
    }

    /// Builds a remote destination using the supplied networking details.
    #[must_use]
    pub fn remote_destination(&self, networking: &InstanceNetworking) -> SyncDestination {
        SyncDestination::Remote {
            user: self.ssh_user.clone(),
            host: networking.public_ip.to_string(),
            port: networking.ssh_port,
            path: Utf8PathBuf::from(&self.remote_path),
        }
    }

    /// Rejects `value` when it is empty or only whitespace.
    fn require_value(value: &str, field: &str) -> Result<(), SyncError> {
        Self::require_optional_value(Some(value), field)
    }
}

/// Errors surfaced while performing synchronization or remote execution.
#[derive(Clone, Debug, Error, Eq, PartialEq)]
pub enum SyncError {
    /// Raised when configuration is missing required values. The error message
    /// includes guidance on how to provide the value via environment variable
    /// or configuration file.
    #[error("missing {field}: set MRIYA_SYNC_{env_suffix} or add {field} to mriya.toml", env_suffix = field.to_uppercase())]
    InvalidConfig {
        /// Configuration field that failed validation.
        field: String,
    },
    /// Raised when `ssh_access = ephemeral` is combined with an identity file.
    ///
    /// The ephemeral mode generates its own identity, so a configured key would
    /// either be silently ignored or silently replace the generated one. Both
    /// settings are named so the operator can choose which to drop.
    #[error(
        "ssh_access = ephemeral cannot be combined with ssh_identity_file; unset \
         MRIYA_SYNC_SSH_IDENTITY_FILE or remove ssh_identity_file from mriya.toml, or \
         set MRIYA_SYNC_SSH_ACCESS to project-key or external"
    )]
    SshAccessConflict,
    /// Raised when a `~/` path needs a `HOME` the environment cannot decode.
    ///
    /// The expansion helper reports the environment failure without a path,
    /// because it does not know which value was being expanded; this variant
    /// adds the identity file so the message names what the user configured
    /// and says what will work instead.
    #[error(
        "cannot expand SSH identity file `{path}`: HOME is set to a value that is not valid UTF-8; set HOME to a UTF-8 directory or configure an absolute ssh_identity_file"
    )]
    HomeUnavailable {
        /// Configured identity file that needed the expansion.
        path: String,
        /// Underlying environment failure.
        source: super::util::HomeUnavailable,
    },
    /// Raised when the source directory does not exist.
    #[error("sync source directory missing: {path}")]
    MissingSource {
        /// Path that was expected to be synchronized.
        path: Utf8PathBuf,
    },
    /// Raised when a command cannot be spawned.
    #[error("failed to spawn {program}: {message}")]
    Spawn {
        /// Command that failed to start.
        program: String,
        /// Operating system error string.
        message: String,
    },
    /// Raised when a started command's output could not be forwarded.
    ///
    /// Kept separate from [`SyncError::Spawn`] because the command has
    /// already started: a caller deciding whether a remote action may have
    /// run must not treat this failure as proof it never began.
    #[error("failed to forward output from {program}: {message}")]
    Forwarding {
        /// Command whose output could not be forwarded.
        program: String,
        /// Operating system or forwarder error string.
        message: String,
    },
    /// Raised when waiting for a started command failed.
    ///
    /// Kept separate from [`SyncError::Spawn`] for the same reason as
    /// [`SyncError::Forwarding`]: the command has already started.
    #[error("failed to wait for {program}: {message}{stop_note}")]
    Wait {
        /// Command whose completion could not be observed.
        program: String,
        /// Original operating system error string.
        message: String,
        /// Why the process could not be signalled after the wait failure.
        ///
        /// Empty when the failure did not affect signalling. A non-empty note
        /// means ownership of the leader could not be established, so neither
        /// its process group nor its process ID was signalled and a descendant
        /// may remain alive.
        stop_note: String,
    },
    /// Raised when a command was killed because the attempt deadline passed.
    ///
    /// This is distinct from a command failure: the command may have been
    /// progressing normally, but the attempt's declared lifetime left no time
    /// for it to finish, so it was stopped rather than allowed to overrun.
    #[error("{program} was stopped because the attempt reached its declared lifetime{stop_note}")]
    DeadlineExceeded {
        /// Command that was stopped.
        program: String,
        /// Why the process group could not be signalled, when it could not.
        ///
        /// Empty in the ordinary case. A non-empty note means the direct
        /// child was killed but descendants in its group may have survived.
        stop_note: String,
    },
    /// Raised when cancellation stopped a command that declared no deadline.
    ///
    /// This is distinct from [`SyncError::DeadlineExceeded`]: no lifetime was
    /// declared, so the stop was requested rather than caused by an expired
    /// budget. `stop_note` carries a surviving-descendant warning when an
    /// output drain had to be detached.
    #[error("{program} was stopped because the operation was cancelled{stop_note}")]
    Cancelled {
        /// Command that was stopped.
        program: String,
        /// Why output collection had to be detached, when it did.
        ///
        /// Empty when the drain finished within its grace period. A non-empty
        /// note means a descendant may still hold an output pipe.
        stop_note: String,
    },
    /// Raised when `rsync` completes with a non-zero exit code.
    #[error("{program} exited with status {status_text}: {stderr}")]
    CommandFailure {
        /// Command name used for the attempted operation.
        program: String,
        /// Exit status as reported by the OS.
        status: Option<i32>,
        /// Human readable representation of the exit status.
        status_text: String,
        /// Stderr captured from the process.
        stderr: String,
    },
}
