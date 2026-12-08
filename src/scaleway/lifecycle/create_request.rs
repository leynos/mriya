//! JSON request bodies for creating a Scaleway instance.
//!
//! The create request names the boot volume explicitly, so the disk that gets
//! provisioned is the one the plan chose rather than a provider default. It
//! carries only the fields the provider accepts: `stopped` and `cloud_init`
//! are deliberately absent, because the provider rejects both as extra keys
//! and cloud-init is uploaded separately once the server exists. The body
//! scopes the instance to `project` alone: the Instances API accepts precisely
//! one of `project` and `organization` and rejects a body containing both.
//! The response model and the lifecycle methods live in `create.rs`.

use std::collections::HashMap;

use serde::Serialize;

use crate::{boot_volume::BootVolumePlan, scaleway::provider_id};

/// Suffix `boot` carries on the single volume entry the create request sends.
pub(super) const BOOT_VOLUME_INDEX: &str = "0";

/// JSON body for the create-server call.
///
/// This mirrors what the code sends: the explicit boot volume and the project
/// that owns the instance. The body never carries `organization`, because the
/// Instances API accepts precisely one of `project` and `organization` and
/// rejects a body containing both. `stopped` and `cloud_init` are likewise
/// absent: the provider rejects them as extra keys, and user-data is uploaded
/// separately once the server exists.
///
/// # Examples
///
/// ```ignore
/// // The project scopes the instance, the boot volume is always present at
/// // index "0", and no organization is sent.
/// let body = CreateServerRequest { .. };
/// let json = serde_json::to_value(&body)?;
/// assert_eq!(json["project"], "proj-1");
/// assert!(json.get("organization").is_none());
/// assert_eq!(json["volumes"]["0"]["boot"], true);
/// ```
#[derive(Serialize)]
pub(super) struct CreateServerRequest {
    /// Generated instance name, `mriya-` followed by a random UUID.
    pub(super) name: String,
    /// Instance type to provision, such as `DEV1-S`.
    pub(super) commercial_type: String,
    /// Identifier of the image to boot from.
    pub(super) image: String,
    /// Project that will own the instance.
    pub(super) project: String,
    /// Requests a routed IP address for the instance.
    pub(super) routed_ip_enabled: bool,
    /// Requests that a dynamic public IP address be allocated.
    pub(super) dynamic_ip_required: bool,
    /// Tags for identifying and cleaning up mriya-created instances.
    pub(super) tags: Vec<String>,
    /// The boot volume, always at index `"0"`.
    pub(super) volumes: HashMap<String, CreateBootVolume>,
}

/// The `volumes["0"]` template for the boot disk.
///
/// `name` and `base_snapshot` are omitted: the provider derives the snapshot
/// from the `image` field, and the documented "create a volume from a snapshot
/// of an image" case leaves both optional.
///
/// # Examples
///
/// ```ignore
/// let template = CreateBootVolume {
///     volume_type: String::from("l_ssd"),
///     size: 20_000_000_000,
///     boot: true,
/// };
/// let json = serde_json::to_value(&template)?;
/// assert_eq!(json, serde_json::json!({
///     "volume_type": "l_ssd", "size": 20_000_000_000u64, "boot": true,
/// }));
/// ```
#[derive(Serialize)]
pub(super) struct CreateBootVolume {
    /// Provider volume type, such as `l_ssd` or `sbs_volume`.
    pub(super) volume_type: String,
    /// Disk size in bytes, aligned to the provider's 512-byte increment.
    pub(super) size: u64,
    /// Marks this entry as the volume the instance boots from.
    pub(super) boot: bool,
}

impl CreateBootVolume {
    /// Builds the boot entry from a resolved plan.
    ///
    /// For example, a 20 GB local plan yields `l_ssd`, `20_000_000_000`, and
    /// `boot: true`.
    pub(super) fn from_plan(plan: &BootVolumePlan) -> Self {
        Self {
            volume_type: provider_id(plan.volume_type).to_owned(),
            size: plan.size_bytes,
            boot: true,
        }
    }

    /// The single index the boot entry occupies.
    pub(super) const fn index() -> &'static str { BOOT_VOLUME_INDEX }
}
