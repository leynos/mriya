//! Response models for the create call and the boot entry they report.
//!
//! A rigid provider server type requires every volume entry to carry a `name`
//! and a numeric `size`, but an SBS root entry omits `name` and reports
//! `size: null`. These models require only the fields lifecycle decisions read,
//! and keep volume entries raw until a caller selects the one it needs.

use std::collections::HashMap;

use serde::Deserialize;

use super::{InstanceSnapshot, create_request::CreateBootVolume};
use crate::{
    boot_volume::BootVolumeType,
    ownership::{AllocationScope, UnaccountedPublicAddress},
    scaleway::{RunIdentity, run_identity::parse_production_tags, types::Action},
};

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
    /// Zone the provider placed the server in, when it reports one.
    ///
    /// Kept so a reconciled re-read can be checked against the scope the
    /// listing was filtered by; an omitted value is accepted because the
    /// request URL already names the zone.
    #[serde(default)]
    pub(in crate::scaleway) zone: String,
    /// Project that owns the server, when the provider reports one.
    #[serde(default)]
    pub(in crate::scaleway) project: String,
    /// Provider-reported state, normally `stopped`.
    pub(in crate::scaleway) state: String,
    /// Actions the provider currently permits.
    #[serde(default, deserialize_with = "super::null_as_default")]
    pub(in crate::scaleway) allowed_actions: Vec<String>,
    /// Tags attached to the server.
    ///
    /// A server recovered by an exact production run tag carries the identity
    /// and expiry tags in the same request; reading them back lets recovery
    /// verify that the server still belongs to this run before recording its
    /// attached root as owned.
    #[serde(default)]
    pub(in crate::scaleway) tags: Vec<String>,
    /// Legacy single public IPv4 address, if one was reported.
    #[serde(default)]
    pub(in crate::scaleway) public_ip: Option<CreatedPublicIp>,
    /// Public IPv4 addresses reported as a list.
    ///
    /// Providers can report an address only in this list, so recording only
    /// the legacy field would lose the identifier cleanup needs to release a
    /// surviving address.
    #[serde(default, deserialize_with = "super::null_as_default")]
    pub(in crate::scaleway) public_ips: Vec<CreatedPublicIp>,
    /// Attached volumes keyed by index, absent when the provider sent no
    /// `volumes` object.
    ///
    /// The distinction matters: an absent object is not evidence that nothing
    /// is attached, and a caller that treated it as such could conclude a cache
    /// volume was detached when it was not. Entries stay raw until a caller
    /// selects one, so an unfamiliar non-root entry cannot fail the response.
    #[serde(default)]
    pub(in crate::scaleway) volumes: Option<HashMap<String, serde_json::Value>>,
    /// Whether this server was decoded directly from the create response.
    ///
    /// A re-read through the ordinary instance endpoint is a later observation:
    /// its attachment map is not create-time evidence for which volume was the
    /// allocation root. The field is skipped by serde so a plain decode stays
    /// conservative and only the create-response decoder opts in.
    #[serde(skip)]
    pub(in crate::scaleway) from_create_response: bool,
    /// Public addresses recovered from an unreadable body that could not be
    /// accounted for.
    ///
    /// Each entry that failed to decode without a usable identifier, or whose
    /// allocation type could not be read, is retained so cleanup keeps the
    /// server until every one is resolved.
    #[serde(skip)]
    pub(in crate::scaleway) unaccounted_addresses: Vec<UnaccountedPublicAddress>,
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
    /// Reports whether the server lives in `zone`, accepting an omitted zone.
    #[must_use]
    pub(in crate::scaleway) fn is_in_zone(&self, zone: &str) -> bool {
        self.zone.trim().is_empty() || self.zone == zone
    }

    /// Reports whether the server belongs to `project`, accepting an omitted
    /// project.
    #[must_use]
    pub(in crate::scaleway) fn is_in_project(&self, project: &str) -> bool {
        self.project.trim().is_empty() || self.project == project
    }

    /// Reports whether the server carries exactly `identity`'s production tag
    /// pair.
    ///
    /// A production create puts the run tag and expiry tag in the request, so
    /// the pair is the durable proof that a reconciled server belongs to this
    /// run. Missing, duplicated, or malformed production-like tags do not
    /// match.
    #[must_use]
    pub(in crate::scaleway) fn has_production_identity(&self, identity: &RunIdentity) -> bool {
        let Ok(Some(parsed)) = parse_production_tags(&self.tags) else {
            return false;
        };
        parsed.run_tag == identity.run_tag()
            && parsed.expires_at_epoch_secs == identity.expires_at_epoch_secs()
    }

    /// Rejects a re-read server the reconciled allocation did not name.
    ///
    /// A follow-up GET after a tag match can return a different server, or one
    /// from another scope. Returning it as the allocation would record an
    /// unrelated server as owned, so a mismatch keeps the tag pending instead.
    ///
    /// # Errors
    ///
    /// Returns a description naming the identity or scope mismatch.
    pub(in crate::scaleway) fn ensure_reconciled_identity(
        &self,
        listed_id: &str,
        scope: &AllocationScope,
    ) -> Result<(), String> {
        if self.id != listed_id {
            return Err(format!(
                "the reconciled server {listed_id} was re-read as {actual}",
                actual = self.id
            ));
        }
        if !self.is_in_zone(&scope.zone) || !self.is_in_project(&scope.project_id) {
            return Err(format!(
                concat!(
                    "the re-read server {actual} is in zone {zone} project {project}, ",
                    "but the ledger is scoped to zone {expected_zone} project ",
                    "{expected_project}",
                ),
                actual = self.id,
                zone = self.zone,
                project = self.project,
                expected_zone = scope.zone,
                expected_project = scope.project_id,
            ));
        }
        Ok(())
    }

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

    /// Returns the root volume this create response reported, when it named one.
    ///
    /// Only a response decoded directly from the create call carries
    /// create-time evidence; a reconciled or refreshed server is a later
    /// observation and reports nothing here. A blank identifier names no
    /// volume, and a malformed root entry is treated as unreported so a create
    /// cannot manufacture evidence from a body this client cannot read.
    ///
    /// For example, a create response whose slot-zero volume is `vol-root`
    /// yields that volume, while a refreshed server yields `None`.
    #[must_use]
    pub(in crate::scaleway) fn reported_root_volume(&self) -> Option<CreatedVolume> {
        if !self.from_create_response {
            return None;
        }
        let Ok(Some((_index, volume))) = self.boot_volume() else {
            return None;
        };
        if volume.id.trim().is_empty() {
            return None;
        }
        Some(volume)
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

/// One create reply: a received response, or a server found by reconciliation.
pub(in crate::scaleway) enum CreateReply<Server> {
    /// The provider answered; the body still needs classification.
    Received {
        /// HTTP status returned.
        status: reqwest::StatusCode,
        /// Response body bytes.
        body: Vec<u8>,
    },
    /// Reconciliation found the allocated server.
    Reconciled(Server),
}
