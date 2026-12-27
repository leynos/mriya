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
    /// or [`SyncError::RemotePathDotComponent`] when `remote_path` contains a
    /// `.` component: collection anchors its remote operand at the first
    /// `/./`, so an internal one would place files under an unexpected local
    /// directory.
    pub fn validate(&self) -> Result<(), SyncError> {
        Self::require_value(&self.rsync_bin, "rsync_bin")?;
        Self::require_value(&self.ssh_bin, "ssh_bin")?;
        Self::require_value(&self.ssh_user, "ssh_user")?;
        Self::require_value(&self.remote_path, "remote_path")?;
        Self::require_optional_value(self.ssh_identity_file.as_deref(), "ssh_identity_file")?;
        Self::require_value(&self.volume_mount_path, "volume_mount_path")?;
        if has_dot_component(&self.remote_path) {
            return Err(SyncError::RemotePathDotComponent {
                path: self.remote_path.clone(),
            });
        }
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

/// Reports whether `path` contains a `.` component.
///
/// Rsync treats the first `/./` in a source operand as the relative-path
/// anchor, so a configured workspace path must not contain one: collection
/// would otherwise mirror files under an unexpected local directory.
fn has_dot_component(path: &str) -> bool { path.split('/').any(|component| component == ".") }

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
    /// Raised when `remote_path` contains a `.` path component.
    ///
    /// Collection anchors its remote operand at the first `/./`, so a
    /// configured `.` component would mirror files under an unexpected local
    /// directory. This is distinct from [`SyncError::InvalidConfig`] because
    /// the value is present; it is merely forbidden.
    #[error(
        "remote_path `{path}` contains a forbidden `.` component: remove `.` path segments from MRIYA_SYNC_REMOTE_PATH or remote_path in mriya.toml"
    )]
    RemotePathDotComponent {
        /// The configured remote path that was rejected.
        path: String,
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
    /// Raised when a collection destination is not an absolute path.
    ///
    /// rsync reads an operand containing `:` as `host:path`, so a relative
    /// local destination could be mistaken for a remote one.
    #[error("collection destination must be an absolute path: {path}")]
    NonAbsoluteDestination {
        /// The relative destination that was rejected.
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
    /// Raised when a remote command completes with a non-zero exit code.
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

impl SyncError {
    /// Builds a [`SyncError::CommandFailure`] for a command that exited non-zero.
    ///
    /// A missing exit status reads as `"unknown"`, so a command killed by a
    /// signal is still reported without pretending it returned a number.
    ///
    /// For example, exit status 7 with empty standard error yields status text
    /// `"7"` and preserves the captured standard error.
    pub(crate) fn command_failure(program: &str, code: Option<i32>, stderr: String) -> Self {
        let status_text = code.map_or_else(
            || String::from("unknown"),
            |exit_code| exit_code.to_string(),
        );
        Self::CommandFailure {
            program: program.to_owned(),
            status: code,
            status_text,
            stderr,
        }
    }
}
