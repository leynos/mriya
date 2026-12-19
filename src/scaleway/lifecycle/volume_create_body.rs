//! Decoding a Block Storage volume-create response.
//!
//! A successful response is only usable when it names a volume identifier this
//! client can address verbatim and places it in the zone the request targeted.
//! Anything else is handed back to the reconciliation path, which searches by
//! the per-attempt tag instead of trusting a handle.

use super::super::types::SbsVolume;
use crate::volume::VolumeRequest;

/// Why a successful create body did not identify the requested allocation.
pub(super) struct CreateBodyFailure {
    /// Description used in the reconciliation message.
    pub(super) cause: String,
    /// Short description used for the uncertainty lifecycle event.
    pub(super) note: &'static str,
}

/// Reports whether `id` can be used verbatim as one volume path segment.
///
/// Provider volume identifiers are UUIDs, so ASCII alphanumerics, `-` and `_`
/// cover every usable value. Anything else is refused rather than trimmed or
/// encoded: changing the identifier could make a later request address a
/// different volume.
pub(super) fn is_usable_volume_id(id: &str) -> bool {
    !id.is_empty()
        && id
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || ch == '-' || ch == '_')
}

/// Decodes a successful create body into the volume it names.
///
/// A body only identifies the requested allocation when it carries a usable
/// identifier in the requested zone and project, together with the per-attempt
/// tag. Anything else is returned as a failure so the caller reconciles through
/// the attempt tag rather than trusting a handle that a later rollback might
/// use to delete a volume this request does not own.
pub(super) fn decode_created_volume(
    request: &VolumeRequest,
    attempt_tag: &str,
    body: &str,
) -> Result<SbsVolume, CreateBodyFailure> {
    match serde_json::from_str::<SbsVolume>(body) {
        Ok(volume) => {
            // A blank identifier cannot name the volume that was created, so it
            // is treated like a missing one: the attempt tag may still identify
            // the allocation for reconciliation.
            if !is_usable_volume_id(&volume.id) {
                return Err(CreateBodyFailure {
                    cause: String::from(
                        "created volume response carried a blank or unusable id, so the volume cannot be addressed",
                    ),
                    note: "did not name a usable volume",
                });
            }
            if volume.zone != request.zone {
                return Err(CreateBodyFailure {
                    cause: format!(
                        "created volume {} was reported in zone {}, not the requested zone {}",
                        volume.id, volume.zone, request.zone
                    ),
                    note: "named a volume outside the requested zone",
                });
            }
            if volume.project_id != request.project_id {
                return Err(CreateBodyFailure {
                    cause: format!(
                        "created volume {} was reported for project {}, not the requested project {}",
                        volume.id, volume.project_id, request.project_id
                    ),
                    note: "named a volume outside the requested project",
                });
            }
            if !volume.tags.iter().any(|tag| tag == attempt_tag) {
                return Err(CreateBodyFailure {
                    cause: format!(
                        "created volume {} did not carry attempt tag {attempt_tag}",
                        volume.id
                    ),
                    note: "did not carry the attempt tag",
                });
            }
            Ok(volume)
        }
        Err(error) => Err(CreateBodyFailure {
            cause: error.to_string(),
            note: "could not be read",
        }),
    }
}
