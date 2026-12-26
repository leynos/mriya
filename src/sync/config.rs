//! Synchronization configuration structures and validation.
//!
//! This module defines [`SyncConfig`] for SSH and rsync settings, along with
//! associated error types. Configuration is loaded via `ortho-config` which
//! merges defaults, configuration files, and environment variables.

use camino::Utf8PathBuf;
use ortho_config::OrthoConfig;
use serde::Deserialize;
use thiserror::Error;

use super::types::SyncDestination;
use crate::{backend::InstanceNetworking, config_diagnostics::render_without_cli_routes};

/// Default remote working directory used for rsync.
pub const DEFAULT_REMOTE_PATH: &str = "/home/ubuntu/project";

/// Default mount path for the persistent cache volume.
pub const DEFAULT_VOLUME_MOUNT_PATH: &str = "/mriya";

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
    /// Remote path to receive the repository contents. Must be absolute.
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
    /// # Returns
    ///
    /// `Ok(())` when required values are present and guest path spellings pass
    /// configuration validation. It does not check that the paths exist or are
    /// mounted on the guest.
    ///
    /// # Errors
    ///
    /// Returns [`SyncError::InvalidConfig`] when any required field is empty,
    /// [`SyncError::RemotePathNotAbsolute`] when `remote_path` is relative,
    /// [`SyncError::MountPathNotAbsolute`] when `volume_mount_path` is
    /// relative, and [`SyncError::MountPathLineBreak`] when
    /// `volume_mount_path` spans more than one line.
    pub fn validate(&self) -> Result<(), SyncError> {
        Self::require_value(&self.rsync_bin, "rsync_bin")?;
        Self::require_value(&self.ssh_bin, "ssh_bin")?;
        Self::require_value(&self.ssh_user, "ssh_user")?;
        Self::require_value(&self.remote_path, "remote_path")?;
        Self::require_absolute(&self.remote_path)?;
        Self::require_optional_value(self.ssh_identity_file.as_deref(), "ssh_identity_file")?;
        Self::require_value(&self.volume_mount_path, "volume_mount_path")?;
        Self::require_absolute_mount_path(&self.volume_mount_path)?;
        Self::require_single_line(&self.volume_mount_path, "volume_mount_path")?;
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

    /// Rejects a `remote_path` that is not an absolute guest path.
    ///
    /// Rsync builds its destination and the cache exclusion from this value,
    /// so a relative path (including one beginning with `..`) would be resolved
    /// against the remote login directory instead of the path the cache guard
    /// compares, letting a workspace bypass the cache protection.
    fn require_absolute(remote_path: &str) -> Result<(), SyncError> {
        if remote_path.starts_with('/') {
            return Ok(());
        }
        Err(SyncError::RemotePathNotAbsolute {
            remote_path: remote_path.to_owned(),
        })
    }

    /// Rejects a `volume_mount_path` that is not an absolute guest path.
    ///
    /// The cache exclusion and the workspace-inside-cache refusal compare
    /// guest paths lexically, so a relative mount path would never match an
    /// absolute workspace and could let rsync's `--delete` remove cache
    /// entries.
    fn require_absolute_mount_path(mount_path: &str) -> Result<(), SyncError> {
        if mount_path.starts_with('/') {
            return Ok(());
        }
        Err(SyncError::MountPathNotAbsolute {
            mount_path: mount_path.to_owned(),
        })
    }

    /// Rejects a value carrying a newline or carriage return.
    ///
    /// This is a configuration restriction, not a protocol limitation: the
    /// cache-device status protocol escapes and decodes line breaks, so the
    /// report cannot be truncated. The restriction keeps configured paths
    /// single-line for clear diagnostics and shell handling.
    fn require_single_line(value: &str, field: &str) -> Result<(), SyncError> {
        if value.contains(['\n', '\r']) {
            return Err(SyncError::MountPathLineBreak {
                field: field.to_owned(),
            });
        }
        Ok(())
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
    /// Raised when the cache mount path spans more than one line.
    ///
    /// This is a configuration restriction rather than a protocol limitation:
    /// the cache-device status protocol escapes and decodes line breaks, so a
    /// report is not truncated. This is distinct from
    /// [`SyncError::InvalidConfig`] because the setting is present; it is the
    /// value that is unusable.
    #[error(
        "invalid {field}: the cache mount path must be a single line and must not contain a newline or carriage return"
    )]
    MountPathLineBreak {
        /// Configuration field that failed validation.
        field: String,
    },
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
    /// Raised when the remote cache guard refuses to start the workload.
    ///
    /// The guard runs before the workload and exits without executing it, so
    /// its refusal is a setup failure rather than a workload exit status.
    /// Keeping the two apart means a genuine workload exit 1 remains a
    /// workload result.
    #[error("cache setup failed before the workload could start: {message}")]
    CacheSetup {
        /// Diagnostic printed by the refusing guard.
        message: String,
    },
    /// Raised when `remote_path` is not an absolute guest path.
    ///
    /// Rsync builds its destination and the cache exclusion from this value, so
    /// a relative path would be resolved against the remote login directory
    /// instead of the path the cache guard compares.
    #[error(
        "remote_path `{remote_path}` must be an absolute guest path such as /home/ubuntu/project"
    )]
    RemotePathNotAbsolute {
        /// Configured remote workspace path.
        remote_path: String,
    },
    /// Raised when an attached-cache transfer names a wildcard destination.
    ///
    /// Rsync leaves `*`, `?`, `[` and `]` active in a remote operand, so the
    /// remote login shell can expand a configured path to a different
    /// directory than the guard checked. `--delete` would then remove entries
    /// from that directory, so attached transfers refuse such spellings.
    #[error(
        "remote_path `{remote_path}` contains wildcard characters that rsync can expand while a cache is attached; use a literal path"
    )]
    RemotePathWildcard {
        /// Configured remote workspace path containing a wildcard character.
        remote_path: String,
    },
    /// Raised when `volume_mount_path` is not an absolute guest path.
    ///
    /// The cache exclusion compares guest paths lexically, so a relative mount
    /// path would never match an absolute workspace.
    #[error("volume_mount_path `{mount_path}` must be an absolute guest path such as /mriya")]
    MountPathNotAbsolute {
        /// Configured cache mount path.
        mount_path: String,
    },
    /// Raised when the guest resolves the transfer destination through an
    /// alias such as a symbolic link.
    ///
    /// The cache exclusion compares guest paths lexically. A destination that
    /// resolves elsewhere could therefore hide the mounted cache from the
    /// guard and expose its contents to rsync `--delete`.
    #[error(
        "remote destination `{remote_path}` resolves through a symlink or alias; refusing to transfer into it"
    )]
    WorkspaceAliased {
        /// Destination path supplied to the transfer.
        remote_path: String,
    },
    /// Raised when the guest resolves the cache mount path through an alias.
    ///
    /// A mount path that resolves elsewhere makes the lexical cache exclusion
    /// protect the wrong path and leaves the real mounted cache exposed.
    #[error(
        "cache mount path `{mount_path}` resolves through a symlink or alias; refusing to transfer through it"
    )]
    MountAliased {
        /// Configured cache mount path.
        mount_path: String,
    },
    /// Raised when the workspace destination is at or inside the cache mount.
    ///
    /// Rsync runs with `--delete`, so writing the workspace into the mounted
    /// cache would delete cache entries that are absent from the local source.
    #[error(
        "remote_path `{remote_path}` is at or inside the cache mount `{mount_path}`; choose a workspace outside the mounted cache volume"
    )]
    WorkspaceInsideCache {
        /// Configured remote workspace path.
        remote_path: String,
        /// Configured cache mount path.
        mount_path: String,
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
