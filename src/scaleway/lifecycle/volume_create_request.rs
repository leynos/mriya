//! JSON request body for the Scaleway Block Storage create-volume call.
//!
//! The body scopes the volume to `project` alone: the Instances API accepts
//! precisely one of `project` and `organization`, marks `organization`
//! deprecated, and rejects a body containing both. The lifecycle methods that
//! send it live in the sibling `volume_create` module.

use serde::Serialize;

/// JSON body for the Block Storage create-volume call.
///
/// The body scopes the volume to `project` alone: the Instances API accepts
/// precisely one of `project` and `organization`, marks `organization`
/// deprecated, and rejects a body containing both.
///
/// # Examples
///
/// ```ignore
/// let body = CreateVolumeRequest {
///     name: "mriya-cache",
///     project_id: "proj-1",
///     perf_iops: 5_000,
///     from_empty: FromEmpty { size: 20_000_000_000 },
///     tags: vec![String::from("mriya")],
/// };
/// let json = serde_json::to_value(&body)?;
/// assert_eq!(json["perf_iops"], 5_000);
/// assert_eq!(json["from_empty"]["size"], 20_000_000_000u64);
/// ```
#[derive(Serialize)]
pub(super) struct CreateVolumeRequest<'a> {
    /// Volume name as supplied by the caller.
    pub(super) name: &'a str,
    /// Project that will own the volume.
    pub(super) project_id: &'a str,
    /// Requested IOPS, which selects the storage tier.
    pub(super) perf_iops: u32,
    /// Size of a brand-new volume.
    pub(super) from_empty: FromEmpty,
    /// Tags for identifying cache volumes; omitted from the body when empty.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub(super) tags: Vec<String>,
}

/// Size selector for a volume created from scratch.
#[derive(Serialize)]
pub(super) struct FromEmpty {
    /// Volume size in decimal bytes.
    pub(super) size: u64,
}
