//! The created-server response models.
//!
//! Kept apart from the request models so the create module reads as the
//! request sequence, while this module owns the subset of the provider's
//! response that creation and root capture read.

use std::collections::HashMap;

use serde::Deserialize;

use super::{InstanceSnapshot, create::CreateBootVolume};
use crate::scaleway::types::Action;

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

/// The image object the provider echoes on a created server.
#[derive(Debug, Deserialize)]
pub(in crate::scaleway) struct CreatedImage {
    /// Provider image identifier.
    pub(in crate::scaleway) id: String,
    /// Human-readable image name, when the provider sends one.
    #[serde(default)]
    pub(in crate::scaleway) name: Option<String>,
}

/// The public address object the provider nests under `public_ip`.
#[derive(Debug, Deserialize)]
pub(in crate::scaleway) struct CreatedPublicIp {
    /// Dotted-quad address.
    pub(in crate::scaleway) address: String,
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
