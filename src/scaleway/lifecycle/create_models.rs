//! Response models for the create call and the boot entry they report.
//!
//! The SDK's `ScalewayInstance` requires every volume entry to carry a `name`
//! and a numeric `size`, but an SBS root entry omits `name` and reports
//! `size: null`. These models require only the fields lifecycle decisions read,
//! and keep volume entries raw until a caller selects the one it needs.

use std::collections::HashMap;

use serde::Deserialize;

use super::{InstanceSnapshot, create_request::CreateBootVolume};
use crate::{boot_volume::BootVolumeType, scaleway::types::Action};

/// Wrapper for the server object returned by a successful create call.
///
/// Public within the crate so the decoder in `create_response` can name it.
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
    #[serde(default, deserialize_with = "super::null_as_default")]
    pub(in crate::scaleway) allowed_actions: Vec<String>,
    /// Public IPv4 address, if one was allocated.
    #[serde(default)]
    pub(in crate::scaleway) public_ip: Option<CreatedPublicIp>,
    /// Attached volumes keyed by index, absent when the provider sent no
    /// `volumes` object.
    ///
    /// The distinction matters: an absent object is not evidence that nothing
    /// is attached, and a caller that treated it as such could conclude a cache
    /// volume was detached when it was not. Entries stay raw until a caller
    /// selects one, so an unfamiliar non-root entry cannot fail the response.
    #[serde(default)]
    pub(in crate::scaleway) volumes: Option<HashMap<String, serde_json::Value>>,
}

/// The public address object the provider nests under `public_ip`.
#[derive(Debug, Deserialize)]
pub(in crate::scaleway) struct CreatedPublicIp {
    /// Provider identifier of the address allocation.
    ///
    /// The create response is the earliest place the identifier appears, and
    /// recording it here lets cleanup release the address even if the server
    /// is gone before the next refresh. Absent on a provider revision that
    /// omits it.
    #[serde(default)]
    pub(in crate::scaleway) id: Option<String>,
    /// Dotted-quad address, absent when the provider routed no address.
    #[serde(default)]
    pub(in crate::scaleway) address: Option<String>,
    /// Whether the address was allocated dynamically with the server.
    #[serde(default)]
    pub(in crate::scaleway) dynamic: Option<bool>,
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
    #[serde(default, deserialize_with = "super::null_as_default")]
    pub(in crate::scaleway) boot: bool,
}

impl CreatedServer {
    /// Finds and decodes the volume the instance boots from.
    ///
    /// Selects the entry whose raw `boot` flag is `true`, and falls back to
    /// index `"0"` when no entry carries the flag. That fallback matters
    /// because the documented create response does not promise the flag on
    /// every provider version.
    ///
    /// Only the selected entry is decoded, so a malformed volume the caller
    /// does not use cannot fail the response. The caller decides whether a
    /// decode failure means missing or invalid root storage.
    ///
    /// # Errors
    ///
    /// Returns the decoding failure when the selected entry is not the volume
    /// shape this backend reads.
    ///
    /// For example, a server whose only volume is at `"0"` with `boot: false`
    /// still yields that volume.
    pub(in crate::scaleway) fn boot_volume(
        &self,
    ) -> Result<Option<(&str, CreatedVolume)>, serde_json::Error> {
        let Some(volumes) = self.volumes.as_ref() else {
            return Ok(None);
        };
        let selected = volumes
            .iter()
            .find(|(_, raw)| raw.get("boot").and_then(serde_json::Value::as_bool) == Some(true))
            .or_else(|| volumes.get_key_value(CreateBootVolume::index()));
        selected
            .map(|(index, raw)| {
                serde_json::from_value::<CreatedVolume>(raw.clone())
                    .map(|volume| (index.as_str(), volume))
            })
            .transpose()
    }

    /// Builds the snapshot `power_on_if_needed` consumes.
    ///
    /// Borrows rather than consumes because the volumes map is still needed
    /// for root capture when the snapshot is used. A missing address stays
    /// `None`, which the readiness poll treats as "not ready yet".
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
            public_ip: self.public_ip.as_ref().and_then(|ip| ip.address.clone()),
        }
    }
}

/// Reports the boot entry's storage type when the provider sends one.
///
/// Kept here so `create` and the root capture agree on what "the provider
/// reported a type" means.
pub(in crate::scaleway) fn reported_volume_type(volume: &CreatedVolume) -> Option<BootVolumeType> {
    volume
        .volume_type
        .as_deref()
        .and_then(|value| crate::scaleway::parse_volume_type(value).ok())
}
