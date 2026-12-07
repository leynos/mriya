//! Error types for the Scaleway backend.

use scaleway_rs::ScalewayError;
use thiserror::Error;

pub use super::boot_volume_mismatch::BootVolumeMismatchDetails;
use crate::{
    backend::BackendError,
    boot_volume::BootVolumeType,
    config::ConfigError,
    scaleway::{provider_id, unreadable_create::UnreadableCreateResponseDetails},
};

/// Errors raised by the Scaleway backend.
#[derive(Clone, Debug, Error, Eq, PartialEq)]
pub enum ScalewayBackendError {
    /// Raised when the high-level configuration is incomplete.
    #[error("configuration error: {0}")]
    Config(String),
    /// Raised when a request is missing a required field.
    #[error("invalid instance request: {0}")]
    Validation(String),
    /// Raised when the requested image label cannot be resolved.
    #[error("image '{label}' (arch {arch}) not found in zone {zone}")]
    ImageNotFound {
        /// Image label passed by the caller.
        label: String,
        /// Architecture requested by the caller.
        arch: String,
        /// Zone used for the lookup.
        zone: String,
    },
    /// Raised when an image exists but its root volume cannot back the
    /// requested boot-storage type.
    ///
    /// Boxed because the details are large and this error travels by value
    /// through every backend result.
    #[error(transparent)]
    ImageStorageIncompatible(Box<ImageStorageIncompatibleDetails>),
    /// Raised when the zone's product catalogue does not list the instance
    /// type, so its storage constraints cannot be checked.
    #[error("instance type '{instance_type}' is not listed in zone {zone}'s product catalogue")]
    ProductCatalogueUnavailable {
        /// Requested commercial type.
        instance_type: String,
        /// Zone whose catalogue was read.
        zone: String,
    },
    /// Raised when the instance type offers a different architecture.
    #[error(
        "instance type '{instance_type}' offers architecture '{offered_arch}', \
         but the request asks for '{requested_arch}'; choose an instance type \
         with --instance-type that provides the requested architecture"
    )]
    BootVolumeArchitectureMismatch {
        /// Requested commercial type.
        instance_type: String,
        /// Architecture the request asks for.
        requested_arch: String,
        /// Architecture the catalogue reports for the type.
        offered_arch: String,
    },
    /// Raised when the requested storage type is not available for the
    /// instance type or the image.
    #[error(
        "cannot use a {volume_type} boot volume on instance type \
         '{instance_type}': {reason}; set SCW_BOOT_VOLUME_TYPE to a supported type"
    )]
    BootVolumeTypeUnavailable {
        /// Requested commercial type.
        instance_type: String,
        /// Storage type that cannot be used.
        volume_type: String,
        /// Why the combination is refused.
        reason: String,
    },
    /// Raised when the requested size cannot hold the image.
    #[error(
        "boot volume of {size_bytes} bytes is smaller than the image's \
         {image_size_bytes} byte root volume, which a {volume_type} boot disk \
         on instance type '{instance_type}' must cover; increase \
         SCW_BOOT_VOLUME_SIZE_GB"
    )]
    BootVolumeBelowImageSize {
        /// Requested commercial type.
        instance_type: String,
        /// Storage type being planned.
        volume_type: String,
        /// Requested size in bytes.
        size_bytes: u64,
        /// Image root size in bytes.
        image_size_bytes: u64,
    },
    /// Raised when the requested size falls outside the accepted range.
    #[error(
        "boot volume of {size_bytes} bytes is outside the {min_size}..={max_size} \
         byte range instance type '{instance_type}' accepts for {volume_type}; \
         set SCW_BOOT_VOLUME_SIZE_GB inside that range"
    )]
    BootVolumeSizeOutOfBounds {
        /// Requested commercial type.
        instance_type: String,
        /// Storage type being planned.
        volume_type: String,
        /// Requested size in bytes.
        size_bytes: u64,
        /// Smallest accepted size in bytes.
        min_size: u64,
        /// Largest accepted size in bytes.
        max_size: u64,
    },
    /// Raised when a computed size is not a multiple of the provider's
    /// 512-byte increment.
    #[error(
        "boot volume size {size_bytes} is not a multiple of {alignment} bytes; \
         set SCW_BOOT_VOLUME_SIZE_GB to a whole-gigabyte size"
    )]
    BootVolumeSizeUnaligned {
        /// Size that failed alignment.
        size_bytes: u64,
        /// Required increment in bytes.
        alignment: u64,
    },
    /// Raised when converting a configured size fails.
    #[error("invalid boot volume setting: {message}")]
    BootVolumeInvalid {
        /// Description of the conversion failure.
        message: String,
    },
    /// Raised when the root volume the provider reported differs from the plan.
    ///
    /// Boxed for the same reason as [`Self::ImageStorageIncompatible`].
    #[error(transparent)]
    BootVolumeMismatch(Box<BootVolumeMismatchDetails>),
    /// Raised when reading an attached Block Storage volume fails.
    #[error("failed to read Block Storage volume {volume_id} in zone {zone}: {message}")]
    BlockVolumeReadFailed {
        /// Volume identifier that could not be read.
        volume_id: String,
        /// Zone where the read was attempted.
        zone: String,
        /// Error message from the provider.
        message: String,
    },
    /// Raised when a successful create response could not be decoded, so the
    /// server it names may exist without a handle to destroy it later.
    ///
    /// The allocation identity is carried structurally because the message is
    /// the only other record of a resource that may still be billing. A
    /// best-effort delete runs first; the details record why it did not confirm
    /// the server gone, and keep the decoding failure as the source.
    ///
    /// Boxed because the details are large and this error travels by value
    /// through every backend result.
    #[error(transparent)]
    UnreadableCreateResponse(Box<UnreadableCreateResponseDetails>),
    /// Raised when a post-create step failed and the best-effort teardown also
    /// failed, so both outcomes are reported rather than the second masking
    /// the first.
    #[error("{message}")]
    CreateCleanupFailed {
        /// The original failure, with the teardown note appended.
        message: String,
        /// The original failure, kept so callers can still classify it.
        #[source]
        source: Box<Self>,
    },
    /// Raised when the server type is not available in the selected zone.
    #[error("instance type '{instance_type}' not available in zone {zone}")]
    InstanceTypeUnavailable {
        /// Requested commercial type.
        instance_type: String,
        /// Target zone.
        zone: String,
    },
    /// Raised when an asynchronous operation exceeds the timeout.
    #[error("timeout waiting for {action} on instance {instance_id}")]
    Timeout {
        /// Action being waited on.
        action: String,
        /// Provider instance identifier.
        instance_id: String,
    },
    /// Raised when waiting for a volume state exceeds the timeout.
    #[error("timeout waiting for {action} on volume {volume_id}")]
    VolumeTimeout {
        /// Action being waited on.
        action: String,
        /// Provider volume identifier.
        volume_id: String,
    },
    /// Raised when the provider answered 404 for an operation.
    ///
    /// A 404 is evidence, not proof: absence is confirmed only by a
    /// successful, identity-checked listing.
    #[error("{operation} returned not found: {message}")]
    NotFound {
        /// Operation that returned 404.
        operation: String,
        /// Provider message for the response.
        message: String,
    },
    /// Raised when the provider denied authentication or authorization.
    ///
    /// Cleanup treats this as a failure: it cannot prove the resource is
    /// gone, and silently ignoring it would report a leak as clean.
    #[error("{operation} was denied with HTTP {status}: {message}")]
    AccessDenied {
        /// Operation that was denied.
        operation: String,
        /// HTTP status, 401 or 403.
        status: u16,
        /// Provider message for the response.
        message: String,
    },
    /// Raised when a create request may or may not have been applied.
    #[error("{operation} outcome is ambiguous: {message}")]
    AmbiguousOutcome {
        /// Operation whose outcome is unknown.
        operation: String,
        /// Why the outcome could not be decided.
        message: String,
    },
    /// Raised when reconciliation found no resource carrying the allocation
    /// tag after an ambiguous create.
    #[error(
        "allocation outcome unknown for {kind} {tag} in zone {zone}: {detail}; \
         run `mriya recover` to reconcile"
    )]
    AllocationOutcomeUnknown {
        /// Kind of resource whose allocation is uncertain.
        kind: crate::ownership::ResourceKind,
        /// Allocation correlation tag.
        tag: String,
        /// Zone the allocation was requested in.
        zone: String,
        /// Why the outcome could not be decided.
        detail: String,
    },
    /// Raised when the ownership journal cannot be written.
    #[error("failed to persist the ownership journal: {message}")]
    Journal {
        /// Human-readable persistence failure.
        message: String,
    },
    /// Raised when the instance never exposes a public IP.
    #[error("instance {instance_id} missing public IPv4 address")]
    MissingPublicIp {
        /// Provider instance identifier.
        instance_id: String,
    },
    /// Raised when teardown leaves a server visible in the API.
    #[error("instance {instance_id} still present after teardown")]
    ResidualResource {
        /// Provider instance identifier.
        instance_id: String,
    },
    /// Raised when an instance cannot be powered on.
    #[error("instance {instance_id} in state {state} cannot be powered on")]
    PowerOnNotAllowed {
        /// Provider instance identifier.
        instance_id: String,
        /// Current state reported by the provider.
        state: String,
    },
    /// Raised when cloud-init user-data cannot be set on a created instance.
    /// No cache volume is attached yet, so deleting the server is safe.
    #[error("failed to set cloud-init user-data on instance {instance_id}: {message}")]
    UserDataFailed {
        /// Provider instance identifier.
        instance_id: String,
        /// Why the provider refused the upload, or the state that made it unsafe.
        message: String,
    },
    /// Raised when a server cannot be stopped before rollback deletion.
    #[error("instance {instance_id} in state {state} offers no action to stop it")]
    PowerOffNotAllowed {
        /// Provider instance identifier.
        instance_id: String,
        /// Current state reported by the provider.
        state: String,
    },
    /// Raised when a user-data failure was followed by a failed rollback.
    /// The primary error is kept as the source for classification.
    #[error("{primary} (cleanup also failed: {cleanup})")]
    UserDataRollbackFailed {
        /// The original user-data failure.
        #[source]
        primary: Box<Self>,
        /// The failure from the rollback delete.
        cleanup: Box<Self>,
    },
    /// Wrapper for provider failures that may have reached the provider, so a
    /// create returning this variant may still have allocated a resource.
    #[error("provider error: {message}")]
    Provider {
        /// Message returned by the provider SDK.
        message: String,
    },
    /// The provider answered and rejected the request.
    ///
    /// Unlike [`ScalewayBackendError::Provider`], this is a definite refusal:
    /// no resource was created, so it is not an uncertain allocation.
    #[error("provider rejected the request: {message}")]
    Rejected {
        /// Message the provider returned with its refusal.
        message: String,
    },
    /// Raised when a volume cannot be attached to an instance.
    ///
    /// The status decides whether the change can have applied.
    #[error(
        "failed to attach volume {volume_id} to instance {instance_id} \
         (status {status}): {message}"
    )]
    VolumeAttachmentFailed {
        /// Volume identifier that could not be attached.
        volume_id: String,
        /// Instance identifier.
        instance_id: String,
        /// HTTP status the provider returned.
        status: u16,
        /// Error message from the provider.
        message: String,
    },
    /// Raised when a volume cannot be detached from an instance.
    #[error(
        "failed to detach volume {volume_id} from instance {instance_id} \
         (status {status}): {message}"
    )]
    VolumeDetachFailed {
        /// Volume identifier that could not be detached.
        volume_id: String,
        /// Instance identifier.
        instance_id: String,
        /// HTTP status the provider returned.
        status: u16,
        /// Error message from the provider.
        message: String,
    },
    /// Raised when a volume cannot be created.
    #[error("failed to create volume {name} in zone {zone}: {message}")]
    VolumeCreateFailed {
        /// Volume name requested.
        name: String,
        /// Zone where creation was attempted.
        zone: String,
        /// Error message from the provider.
        message: String,
    },
    /// Raised when the specified volume does not exist or is not accessible.
    #[error("volume {volume_id} not found in zone {zone}")]
    VolumeNotFound {
        /// Volume identifier that was not found.
        volume_id: String,
        /// Zone where lookup was attempted.
        zone: String,
    },
}

/// Details of an image whose root volume cannot back a boot volume.
///
/// Kept separate from the error enum so the enum stays small enough to travel
/// by value; see `ScalewayBackendError::ImageStorageIncompatible`.
#[derive(Clone, Debug, Eq, PartialEq, Error)]
#[error(
    "image '{label}' (arch {arch}) in zone {zone} has root volume type \
     '{observed}', which cannot back {requested}",
    requested = requested.map_or_else(
        || String::from("any boot volume"),
        |kind| format!("a {} boot volume", provider_id(kind)),
    )
)]
pub struct ImageStorageIncompatibleDetails {
    /// Image label passed by the caller.
    pub label: String,
    /// Architecture requested by the caller.
    pub arch: String,
    /// Zone used for the lookup.
    pub zone: String,
    /// Distinct root-volume types the candidate images reported.
    pub observed: String,
    /// Storage type the profile asked for, if any.
    pub requested: Option<BootVolumeType>,
}

impl From<ImageStorageIncompatibleDetails> for ScalewayBackendError {
    fn from(value: ImageStorageIncompatibleDetails) -> Self {
        Self::ImageStorageIncompatible(Box::new(value))
    }
}

impl From<ScalewayError> for ScalewayBackendError {
    fn from(value: ScalewayError) -> Self {
        Self::Provider {
            message: value.to_string(),
        }
    }
}

impl From<BackendError> for ScalewayBackendError {
    fn from(value: BackendError) -> Self {
        match value {
            BackendError::Validation(field) => Self::Validation(field),
        }
    }
}

impl From<ConfigError> for ScalewayBackendError {
    fn from(value: ConfigError) -> Self { Self::Config(value.to_string()) }
}
