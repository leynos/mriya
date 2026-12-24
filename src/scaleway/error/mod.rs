//! Error types for the Scaleway backend.

use thiserror::Error;

pub use super::boot_volume_mismatch::BootVolumeMismatchDetails;
use crate::{
    scaleway::unreadable_create::UnreadableCreateResponseDetails,
    volume::{VolumeRequestError, VolumeTier},
};
mod boot_volume;
mod details;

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
    /// Raised when an image's root volume cannot back the requested storage type.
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
    /// Raised when the requested boot-volume size is unusable.
    #[error(transparent)]
    BootVolumeSize(BootVolumeSizeError),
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
    ///
    /// The original failure stays the source so callers can still classify it.
    /// [`ScalewayBackendError::cache_may_be_attached`] inspects that cause: a
    /// refused or never sent attachment proves the cache was not attached,
    /// while every other cause leaves the outcome unconfirmed.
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
    /// Raised when a volume lookup finds nothing in the requested zone.
    /// A legacy `b_ssd` volume may also answer 404, so the message points at
    /// the migration guide as well as the same-zone requirement.
    #[error(
        "volume {volume_id} was not found in zone {zone}; the volume and the instance must be in the same Availability Zone. If the identifier names a legacy b_ssd volume, this API does not list it: migrate it with the snapshot export/import steps in docs/cache-volume-migration.md"
    )]
    VolumeNotInZone {
        /// Volume identifier that was looked up.
        volume_id: String,
        /// Zone where lookup was attempted.
        zone: String,
    },
    /// Raised when the configured volume request is invalid.
    #[error("invalid volume request: {0}")]
    VolumeRequest(#[from] VolumeRequestError),
    /// Raised when a volume belongs to a different project than configured.
    #[error(
        "volume {volume_id} belongs to project {actual_project_id}, not the configured project {expected_project_id}; use a volume from the configured project"
    )]
    VolumeProjectMismatch {
        /// Volume identifier whose project did not match.
        volume_id: String,
        /// Project identifier from configuration.
        expected_project_id: String,
        /// Project identifier reported by the provider.
        actual_project_id: String,
    },
    /// Raised when a volume is already attached to a resource.
    #[error("cache volume {volume_id} is already attached ({references}); {recovery}")]
    VolumeAlreadyAttached {
        /// Volume identifier that was already attached.
        volume_id: String,
        /// Comma-separated description of the current references.
        references: String,
        /// Complete command, or lookup instruction, for removing the
        /// attachment.
        recovery: String,
    },
    /// Raised when a volume exists but is not in the `available` status.
    #[error("volume {volume_id} is in status '{status}'; {guidance}")]
    VolumeUnavailable {
        /// Volume identifier that was not ready.
        volume_id: String,
        /// Status observed when the volume was rejected.
        status: String,
        /// Recovery instruction appropriate to the status.
        guidance: String,
    },
    /// Raised when a volume never reaches the expected status.
    #[error(
        "timed out waiting for volume {volume_id} to become '{expected}'; last observed status was '{last_status}'"
    )]
    VolumeStatusTimeout {
        /// Volume identifier that was polled.
        volume_id: String,
        /// Status the caller was waiting for.
        expected: String,
        /// Last status observed before the deadline.
        last_status: String,
    },
    /// Raised when a configured volume uses the retired Block Storage class.
    #[error(
        "volume {volume_id} uses the legacy b_ssd storage class, which Mriya does not format, attach or reinterpret; migrate it with the snapshot export/import steps in docs/cache-volume-migration.md"
    )]
    VolumeLegacy {
        /// Legacy volume identifier.
        volume_id: String,
    },
    /// Raised when the requested tier is not offered in the zone.
    #[error(
        "volume tier '{tier}' is not available in zone {zone}; list the zone's volume types with `scw block volume-type list zone={zone}` and choose one it offers"
    )]
    VolumeTierUnavailable {
        /// Tier that was requested.
        tier: VolumeTier,
        /// Zone where the tier was requested.
        zone: String,
    },
    /// Raised when the provider rejects a volume deletion.
    #[error("failed to delete volume {volume_id}: {message}")]
    VolumeDeleteFailed {
        /// Volume identifier that could not be deleted.
        volume_id: String,
        /// Error message from the provider.
        message: String,
    },
    /// Raised when the provider omits a volume's attachment state.
    #[error(
        "volume {volume_id} has no attachment state in the provider response; refusing to attach it as a cache"
    )]
    VolumeAttachmentUnknown {
        /// Volume whose attachment state is unknown.
        volume_id: String,
    },
    /// Raised when an existing cache's size is outside the supported range.
    #[error(
        "existing cache volume {volume_id} is {size_bytes} bytes, outside the supported range; {guidance}"
    )]
    VolumeSizeUnsupported {
        /// Volume whose size was refused.
        volume_id: String,
        /// Size the provider reported.
        size_bytes: u64,
        /// Supported contract and the remedy.
        guidance: String,
    },
    /// Raised when an accepted attachment returned an unverifiable map.
    #[error(
        "volume {volume_id} may be attached to instance {instance_id}, but the returned volume map could not be verified: {message}"
    )]
    VolumeAttachmentUnverified {
        /// Volume whose attachment could not be verified.
        volume_id: String,
        /// Instance that may hold the volume.
        instance_id: String,
        /// Description of the map violation.
        message: String,
    },
    /// Raised when a volume cannot be detached, so the server is retained.
    #[error(
        "failed to detach volume {volume_id} from instance {instance_id}: {message}; the server was retained to protect the cache. Check the server's attachments and, if the cache is still attached, detach it with `scw instance server detach-volume server-id={instance_id} volume-id={volume_id} zone={zone}`; then confirm the volume is available before deleting either resource"
    )]
    VolumeDetachRetainsServer {
        /// Volume identifier that could not be detached.
        volume_id: String,
        /// Instance that still holds the volume.
        instance_id: String,
        /// Zone of both resources.
        zone: String,
        /// Error message from the provider.
        message: String,
    },
    /// Raised when rollback after a failed create could not clean up.
    #[error("{original} (rollback also failed: {cleanup})")]
    RollbackFailed {
        /// Original failure that triggered the rollback.
        original: Box<Self>,
        /// Description of the failed cleanup step.
        cleanup: String,
        /// Whether the cache may still be attached to a retained server.
        cache_may_be_attached: bool,
    },
}
pub use boot_volume::BootVolumeSizeError;
pub use details::ImageStorageIncompatibleDetails;
