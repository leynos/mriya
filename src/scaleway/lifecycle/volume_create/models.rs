//! Request and response models for Block Storage volume creation.

use serde::{Deserialize, Serialize};

/// Volume type requested for cache volumes (Scaleway Block Storage SSD).
pub(super) const VOLUME_TYPE_BLOCK: &str = "b_ssd";

/// JSON body for the create-volume call.
///
/// The body scopes the volume to `project` alone: the Instances API accepts
/// precisely one of `project` and `organization`, marks `organization`
/// deprecated, and rejects a body containing both.
///
/// # Examples
///
/// ```ignore
/// // An untagged volume omits that key entirely; the project scopes it.
/// let body = CreateVolumeRequest {
///     name: String::from("mriya-cache"),
///     size: 20_000_000_000,
///     volume_type: String::from(VOLUME_TYPE_BLOCK),
///     project: String::from("proj-1"),
///     tags: Vec::new(),
/// };
/// let json = serde_json::to_value(&body)?;
/// assert_eq!(json["volume_type"], "b_ssd");
/// assert_eq!(json["project"], "proj-1");
/// assert!(json.get("organization").is_none());
/// assert!(json.get("tags").is_none());
/// ```
#[derive(Serialize)]
pub(super) struct CreateVolumeRequest {
    /// Volume name as supplied by the caller.
    pub(super) name: String,
    /// Volume size in bytes, taken from `VolumeRequest::size_bytes`.
    pub(super) size: u64,
    /// Provider volume type; always `VOLUME_TYPE_BLOCK` here.
    pub(super) volume_type: String,
    /// Project that will own the volume.
    pub(super) project: String,
    /// Tags for identifying cache volumes; omitted from the body when empty.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub(super) tags: Vec<String>,
}

/// Wrapper for the volume object returned by a successful create call.
///
/// # Examples
///
/// ```ignore
/// // The provider nests the volume under `volume`. Both `id` and `zone` are
/// // required, so both must be present for this to deserialize.
/// let response: CreateVolumeResponse = serde_json::from_str(
///     r#"{"volume":{"id":"vol-1","zone":"fr-par-1"}}"#,
/// )?;
/// assert_eq!(response.volume.id, "vol-1");
/// assert_eq!(response.volume.zone, "fr-par-1");
/// ```
#[derive(Deserialize)]
pub(super) struct CreateVolumeResponse {
    /// The created volume as reported by the provider.
    pub(super) volume: ScalewayVolume,
}

/// The subset of the provider's volume object that creation reads.
///
/// # Examples
///
/// ```ignore
/// // Unknown provider fields are ignored; the identifier and zone are kept.
/// let volume: ScalewayVolume = serde_json::from_str(
///     r#"{"id":"vol-1","zone":"fr-par-1","extra":"ignored"}"#,
/// )?;
/// assert_eq!(volume.id, "vol-1");
/// assert_eq!(volume.zone, "fr-par-1");
/// ```
#[derive(Deserialize)]
pub(super) struct ScalewayVolume {
    /// Provider identifier of the volume.
    pub(super) id: String,
    /// Zone in which the provider placed the volume.
    #[serde(default)]
    pub(super) zone: String,
}
