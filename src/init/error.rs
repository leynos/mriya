//! Error types for the init workflow.

use thiserror::Error;

use super::config_port::VolumeConfigError;
use crate::{config::ConfigError, readiness::AccessReadinessFailure, volume::VolumeTierParseError};

/// Errors raised while loading init configuration.
#[derive(Debug, Error, Eq, PartialEq)]
pub enum InitConfigError {
    /// Raised when configuration parsing fails.
    #[error("init configuration parsing failed: {0}")]
    Parse(String),
    /// Raised when the configured volume size is below the provider minimum.
    #[error(
        "volume size must be at least 5 decimal GB (5,000,000,000 bytes); set MRIYA_INIT_VOLUME_SIZE_GB to a larger value"
    )]
    InvalidVolumeSize,
    /// Raised when the performance tier is not recognized.
    #[error("unsupported volume tier '{value}'; set MRIYA_INIT_VOLUME_TIER to sbs_5k or sbs_15k")]
    InvalidVolumeTier {
        /// Tier value that was rejected.
        value: String,
    },
}

impl From<VolumeTierParseError> for InitConfigError {
    fn from(value: VolumeTierParseError) -> Self { Self::InvalidVolumeTier { value: value.value } }
}

/// Errors raised while preparing an init request.
#[derive(Debug, Error)]
pub enum InitRequestError {
    /// Raised when Scaleway configuration is invalid.
    #[error("scaleway configuration error: {0}")]
    Config(#[from] ConfigError),
    /// Raised when init configuration is invalid.
    #[error("init configuration error: {0}")]
    InitConfig(#[from] InitConfigError),
    /// Raised when building the formatter instance request fails.
    #[error("instance request error: {0}")]
    RequestBuild(String),
    /// Raised when the computed volume name is invalid.
    #[error("volume name must not be empty")]
    InvalidVolumeName,
    /// Raised when the volume size cannot be represented in bytes.
    #[error("volume size is too large to represent")]
    SizeOverflow,
}

/// Errors raised while initializing a cache volume.
#[derive(Debug, Error)]
pub enum InitError<BackendError>
where
    BackendError: std::error::Error + 'static,
{
    /// Raised when configuration updates fail.
    #[error("configuration update failed: {0}")]
    Config(#[from] VolumeConfigError),
    /// Raised when the configuration may name the new volume but could not be
    /// confirmed durable.
    #[error(
        "the configuration at {path} was written but could not be flushed to disk; verify it before relying on the new volume ID"
    )]
    ConfigUnconfirmed {
        /// Configuration path that may not be durable.
        path: camino::Utf8PathBuf,
    },
    /// Raised when a configured volume uses the retired `b_ssd` class.
    #[error(
        "configured volume {volume_id} uses the legacy b_ssd storage class, which this version cannot reuse"
    )]
    LegacyVolumeConfigured {
        /// Volume identifier already configured.
        volume_id: String,
    },
    /// Raised when the environment supplies a volume ID that a file write
    /// cannot replace.
    #[error(
        "volume ID {value} is set by {variable}; unset it before running init, \
         because init can only update the configuration file"
    )]
    EnvironmentVolumeIdSource {
        /// Environment variable that supplied the value.
        variable: &'static str,
        /// Identifier the environment supplies.
        value: String,
    },
    /// Raised when the volume-ID source is present but holds no value.
    #[error("{variable} is set but blank; unset it or give it a volume ID")]
    BlankVolumeIdSource {
        /// Environment variable that supplied the blank value.
        variable: &'static str,
    },
    /// Raised when a file-backed volume ID is configured and overwriting was
    /// not requested.
    ///
    /// Environment-supplied values take the separate path above, where
    /// `--force` cannot help because a file write cannot replace them.
    #[error(
        "default volume ID already configured as {volume_id} in the configuration file; \
         rerun with --force to replace the file-backed value"
    )]
    FileVolumeAlreadyConfigured {
        /// Identifier recorded in the configuration file.
        volume_id: String,
    },
    /// Raised when a request claims a file-backed volume-ID source but records
    /// no configured ID.
    ///
    /// Only [`crate::InitRequest::new`] can produce that combination; the
    /// request is malformed rather than merely unforced, so the guard refuses
    /// it before anything is created, whatever `--force` says.
    #[error(
        "init request records a file-backed volume-ID source but carries no configured \
         volume ID; build it with InitRequest::from_config_with_source or record the environment source"
    )]
    FileVolumeIdSourceWithoutId,
    /// Raised when `--force` is requested on a platform that cannot serialize
    /// the checked configuration update.
    ///
    /// A forced write binds the replacement to the value the caller checked,
    /// which requires an advisory file lock. Where the store has none, the
    /// write is refused before anything is provisioned rather than failing
    /// after the volume and formatter exist.
    #[error(
        "refusing to replace the configured volume ID: --force needs an advisory file lock to serialize the checked update and this platform does not provide one; update default_volume_id in the configuration file by hand instead"
    )]
    ForcedWriteUnsupported,
    /// Raised when volume creation fails.
    #[error("failed to create volume: {0}")]
    Volume(#[source] Box<BackendError>),
    /// Raised when the configured volume cannot be looked up before a
    /// replacement is considered.
    ///
    /// The lookup happens before any volume is created, so reporting a create
    /// failure here would describe something that never ran. The identifier
    /// names the value that was checked, and the provider error stays
    /// inspectable as the source.
    #[error("failed to look up configured volume {volume_id}: {source}")]
    VolumeLookup {
        /// Volume identifier the configuration supplied.
        volume_id: String,
        /// Provider-specific lookup error.
        #[source]
        source: Box<BackendError>,
    },
    /// Raised when the new volume never becomes available.
    #[error("new volume did not become available: {message}")]
    VolumeReady {
        /// Human-readable description of the failure.
        message: String,
        /// Provider-specific error.
        #[source]
        source: Box<BackendError>,
    },
    /// Raised when instance creation fails.
    #[error("failed to provision formatter instance: {0}")]
    Provision(#[source] Box<BackendError>),
    /// Raised when instance readiness checks fail.
    #[error("instance did not become ready: {message}")]
    Wait {
        /// Human-readable description of the failure.
        message: String,
        /// Provider-specific error.
        #[source]
        source: Box<BackendError>,
    },
    /// Raised when no guest disk carries the new volume's serial.
    #[error("cannot format volume {volume_id}: no disk reports its serial ({message})")]
    FormatDeviceNotFound {
        /// Volume the formatter was looking for.
        volume_id: String,
        /// Parsed status details.
        message: String,
    },
    /// Raised when more than one guest disk carries the volume's serial.
    #[error("cannot format volume {volume_id}: more than one disk matches ({message})")]
    FormatDeviceAmbiguous {
        /// Volume the formatter was looking for.
        volume_id: String,
        /// Parsed status details.
        message: String,
    },
    /// Raised when the resolved device is the root disk or its ancestor.
    #[error(
        "refusing to format volume {volume_id}: the resolved device is the root disk or one of its ancestors ({message})"
    )]
    FormatRootDisk {
        /// Volume whose device resolved to the root disk.
        volume_id: String,
        /// Parsed status details.
        message: String,
    },
    /// Raised when the guest's root device cannot be resolved.
    #[error(
        "refusing to format volume {volume_id}: the guest root device could not be identified safely ({message})"
    )]
    FormatRootUnknown {
        /// Volume whose safety could not be established.
        volume_id: String,
        /// Parsed status details.
        message: String,
    },
    /// Raised when the device already carries a filesystem signature.
    #[error(
        "refusing to format volume {volume_id}: the device already has a filesystem signature ({message})"
    )]
    FormatSignaturePresent {
        /// Volume that was not formatted.
        volume_id: String,
        /// Parsed status details, including the detected filesystem type.
        message: String,
    },
    /// Raised when SSH does not authenticate as the configured user.
    #[error("SSH readiness failed: {message}")]
    SshReadiness {
        /// Human-readable description of the failure.
        message: String,
        /// Underlying readiness error.
        #[source]
        source: AccessReadinessFailure,
    },
    /// Raised when the shared bootstrap budget expires before TCP readiness.
    #[error("helper did not become TCP-ready within the bootstrap budget: {message}")]
    BootstrapTimeout {
        /// Human-readable description of the failure.
        message: String,
    },
    /// Raised when formatting fails for any other reason.
    #[error("volume format failed for {volume_id}: {message}")]
    FormatFailed {
        /// Volume that could not be formatted.
        volume_id: String,
        /// Human-readable description of the failure.
        message: String,
    },
    /// Raised when volume detachment fails.
    #[error("failed to detach volume: {message}")]
    Detach {
        /// Human-readable description of the failure.
        message: String,
        /// Provider-specific error.
        #[source]
        source: Box<BackendError>,
    },
    /// Raised when the formatter cannot be stopped or detached, or when it
    /// cannot be destroyed although the detached cache was deleted.
    ///
    /// A stop or detach failure leaves the cache volume possibly still
    /// attached, so detachment must be confirmed before the formatter is
    /// removed; deleting the formatter first could delete the cache too. A
    /// destroy failure whose detached-volume deletion succeeded leaves only
    /// the server behind, so removing the formatter recovers it.
    /// [`Self::TeardownAfterDetach`] is reserved for the case where the
    /// destroy failed and deleting the detached cache also failed.
    #[error("failed to tear down formatter instance: {message}")]
    FormatterTeardown {
        /// Failure description naming the formatter, cache volume and recovery
        /// steps.
        message: String,
        /// Provider-specific error.
        #[source]
        source: Box<BackendError>,
    },
    /// Raised when the formatter server cannot be destroyed after detachment and
    /// deleting the detached cache volume also failed.
    ///
    /// The volume is detached, so it can be deleted with the command in the
    /// message once the formatter is removed.
    #[error(
        "failed to destroy formatter instance: {message}; volume {volume_id} was detached in zone {zone}; delete it with `scw block volume delete {volume_id} zone={zone}`"
    )]
    TeardownAfterDetach {
        /// New volume that was detached but not recorded.
        volume_id: String,
        /// Zone that holds the volume.
        zone: String,
        /// Human-readable description of the failure, including the formatter
        /// removal command.
        message: String,
        /// Provider-specific error.
        #[source]
        source: Box<BackendError>,
    },
    /// Raised when cleanup after a failed init could not remove everything.
    #[error("{original} (rollback also failed: {cleanup})")]
    Rollback {
        /// Original failure that triggered the cleanup, kept as a trait object
        /// so the display text survives without making the enum recursive.
        #[source]
        original: Box<dyn std::error::Error + Send + Sync + 'static>,
        /// Description of the failed cleanup steps, including any retained
        /// volume identifier for manual recovery.
        cleanup: String,
    },
}
