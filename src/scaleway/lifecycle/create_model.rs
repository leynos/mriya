//! The JSON models for the create-server request and response.
//!
//! Kept apart from the create logic so the wire shape can be read without the
//! lifecycle around it. The response is decoded with a local minimal model
//! rather than the SDK's `ScalewayInstance`: the SDK type drops the `boot` flag
//! on volume entries, which is exactly the field that identifies the root
//! volume.

use std::collections::HashMap;

use serde::{Deserialize, Serialize};

use super::InstanceSnapshot;
use crate::{
    boot_volume::BootVolumePlan,
    scaleway::{provider_id, types::Action},
};

/// Suffix `boot` carries on the single volume entry the create request sends.
const BOOT_VOLUME_INDEX: &str = "0";

/// JSON body for the create-server call.
///
/// This mirrors what the code sends, including `stopped`, `cloud_init`, and
/// the explicit boot volume; see issue #176 for the provider's response to
/// `stopped` and `cloud_init`.
///
/// # Examples
///
/// ```ignore
/// // An unset cloud-init and organization are omitted from the body, while the
/// // boot volume is always present at index "0".
/// let body = CreateServerRequest { .. };
/// let json = serde_json::to_value(&body)?;
/// assert!(json.get("cloud_init").is_none());
/// assert_eq!(json["volumes"]["0"]["boot"], true);
/// ```
#[derive(Serialize)]
pub(in crate::scaleway) struct CreateServerRequest {
    /// Generated instance name, `mriya-` followed by a random UUID.
    pub(in crate::scaleway) name: String,
    /// Instance type to provision, such as `DEV1-S`.
    pub(in crate::scaleway) commercial_type: String,
    /// Identifier of the image to boot from.
    pub(in crate::scaleway) image: String,
    /// Project that will own the instance.
    pub(in crate::scaleway) project: String,
    /// Requests a routed IP address for the instance.
    pub(in crate::scaleway) routed_ip_enabled: bool,
    /// Requests that a dynamic public IP address be allocated.
    pub(in crate::scaleway) dynamic_ip_required: bool,
    /// Tags for identifying and cleaning up mriya-created instances.
    pub(in crate::scaleway) tags: Vec<String>,
    /// Requests that the instance be created without being started.
    pub(in crate::scaleway) stopped: bool,
    /// Optional cloud-init user-data, omitted from the body when unset.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(in crate::scaleway) cloud_init: Option<String>,
    /// Optional organization identifier, omitted from the body when unset.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(in crate::scaleway) organization: Option<String>,
    /// The boot volume, always at index `"0"`.
    pub(in crate::scaleway) volumes: HashMap<String, CreateBootVolume>,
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
pub(in crate::scaleway) struct CreateBootVolume {
    /// Provider volume type, such as `l_ssd` or `sbs_volume`.
    volume_type: String,
    /// Disk size in bytes, aligned to the provider's 512-byte increment.
    size: u64,
    /// Marks this entry as the volume the instance boots from.
    boot: bool,
}

impl CreateBootVolume {
    /// Builds the boot entry from a resolved plan.
    ///
    /// For example, a 20 GB local plan yields `l_ssd`, `20_000_000_000`, and
    /// `boot: true`.
    pub(in crate::scaleway) fn from_plan(plan: &BootVolumePlan) -> Self {
        Self {
            volume_type: provider_id(plan.volume_type).to_owned(),
            size: plan.size_bytes,
            boot: true,
        }
    }

    /// The single index the boot entry occupies.
    pub(in crate::scaleway) const fn index() -> &'static str { BOOT_VOLUME_INDEX }
}

/// Wrapper for the server object returned by a successful create call.
///
/// Public within the crate so the decoder in `boot_capture` can name it.
///
/// # Examples
///
/// ```ignore
/// // Only the fields lifecycle creation reads are required; everything else
/// // the provider sends is ignored.
/// let response: CreateServerResponse = serde_json::from_str(
///     r#"{"server":{"id":"srv-1","state":"stopped"}}"#,
/// )?;
/// assert_eq!(response.server.id, "srv-1");
/// ```
#[derive(Deserialize)]
pub(in crate::scaleway) struct CreateServerResponse {
    /// The created instance as reported by the provider.
    pub(in crate::scaleway) server: CreatedServer,
}

/// The subset of the created server that creation and root capture read.
#[derive(Debug, Deserialize)]
pub(in crate::scaleway) struct CreatedServer {
    /// Provider identifier of the new instance.
    pub(in crate::scaleway) id: String,
    /// Provider-reported state, normally `stopped`.
    pub(in crate::scaleway) state: String,
    /// Actions the provider currently permits.
    #[serde(default)]
    pub(in crate::scaleway) allowed_actions: Vec<String>,
    /// Public IPv4 address, if one was allocated.
    #[serde(default)]
    pub(in crate::scaleway) public_ip: Option<CreatedPublicIp>,
    /// Image the provider reports for the instance, when it echoes one.
    #[serde(default)]
    pub(in crate::scaleway) image: Option<CreatedImage>,
    /// Commercial type the provider reports for the instance, when it echoes
    /// one.
    #[serde(default)]
    pub(in crate::scaleway) commercial_type: Option<String>,
    /// Attached volumes keyed by index, absent when the provider sent no
    /// `volumes` object.
    ///
    /// The distinction matters: an absent object is not evidence that nothing
    /// is attached, and a caller that treated it as such could conclude a cache
    /// volume was detached when it was not.
    #[serde(default)]
    pub(in crate::scaleway) volumes: Option<HashMap<String, CreatedVolume>>,
}

/// The public address object the provider nests under `public_ip`.
#[derive(Debug, Deserialize)]
pub(in crate::scaleway) struct CreatedPublicIp {
    /// Dotted-quad address.
    pub(in crate::scaleway) address: String,
}

/// The image object the provider echoes on a created server.
#[derive(Debug, Deserialize)]
pub(in crate::scaleway) struct CreatedImage {
    /// Provider image identifier.
    pub(in crate::scaleway) id: String,
    /// Human-readable image name, when the provider sends one.
    #[serde(default)]
    pub(in crate::scaleway) name: Option<String>,
}

/// One volume entry on a created server.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq)]
pub(in crate::scaleway) struct CreatedVolume {
    /// Provider identifier of the volume.
    pub(in crate::scaleway) id: String,
    /// Capacity in bytes, when the provider reports it.
    #[serde(default)]
    pub(in crate::scaleway) size: Option<u64>,
    /// Provider volume type, when the provider reports it.
    #[serde(default)]
    pub(in crate::scaleway) volume_type: Option<String>,
    /// True for the entry the instance boots from.
    #[serde(default)]
    pub(in crate::scaleway) boot: bool,
}

impl CreatedServer {
    /// Finds the volume the instance boots from.
    ///
    /// Prefers the entry the provider marks `boot`, and falls back to index
    /// `"0"` when no entry carries the flag. That fallback matters because the
    /// documented create response does not promise the flag on every provider
    /// version.
    ///
    /// For example, a server whose only volume is at `"0"` with `boot: false`
    /// still yields that volume.
    pub(in crate::scaleway) fn boot_volume(&self) -> Option<(&str, &CreatedVolume)> {
        let volumes = self.volumes.as_ref()?;
        volumes
            .iter()
            .find(|(_, volume)| volume.boot)
            .map(|(index, volume)| (index.as_str(), volume))
            .or_else(|| {
                volumes
                    .get_key_value(CreateBootVolume::index())
                    .map(|(index, volume)| (index.as_str(), volume))
            })
    }

    /// Builds the snapshot `power_on_if_needed` consumes.
    ///
    /// Borrows rather than consumes because the volumes map is still needed
    /// for root capture when the snapshot is used.
    ///
    /// For example, a stopped server offering `poweron` yields that state and
    /// action.
    pub(in crate::scaleway) fn snapshot_ref(&self) -> InstanceSnapshot {
        InstanceSnapshot {
            id: self.id.clone().into(),
            state: self.state.clone().into(),
            allowed_actions: self
                .allowed_actions
                .iter()
                .cloned()
                .map(Action::from)
                .collect(),
            public_ip: self.public_ip.as_ref().map(|ip| ip.address.clone()),
        }
    }
}
