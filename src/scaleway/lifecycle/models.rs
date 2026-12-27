//! Local response models for the provider payloads mriya reads.
//!
//! A rigid provider server type requires about thirty fields with no defaults,
//! so it cannot decode a partial response and cannot express the identity
//! checks cleanup needs. These models keep only what the lifecycle reads, give
//! every optional field a default, and are the single place that knows how a
//! provider volume family maps to the API that owns it.

use std::collections::HashMap;

use serde::Deserialize;

use super::InstanceSnapshot;
use crate::{
    ownership::StorageFamily,
    scaleway::{
        ScalewayBackendError,
        types::{Action, InstanceId, InstanceState},
    },
};

/// Response wrapper for a single server.
#[derive(Clone, Debug, Deserialize)]
pub(in crate::scaleway) struct ServerResponse {
    /// The server object.
    pub(in crate::scaleway) server: ServerModel,
}

/// Response wrapper for a server list page.
///
/// `servers` is required: a 200 body without it is not a listing, and
/// defaulting it to empty would let the presence check report a server as
/// confirmed absent from a response that never listed anything.
#[derive(Clone, Debug, Deserialize)]
pub(in crate::scaleway) struct ServerList {
    /// Servers on this page.
    pub(in crate::scaleway) servers: Vec<ServerModel>,
}

/// The subset of a server object the lifecycle reads.
#[derive(Clone, Debug, Deserialize)]
pub(in crate::scaleway) struct ServerModel {
    /// Provider identifier.
    pub(in crate::scaleway) id: String,
    /// Zone that holds the server.
    #[serde(default)]
    pub(in crate::scaleway) zone: String,
    /// Project that owns the server.
    #[serde(default, deserialize_with = "super::null_as_default")]
    pub(in crate::scaleway) project: String,
    /// Provider-reported state, such as `running` or `stopped`.
    #[serde(default)]
    pub(in crate::scaleway) state: String,
    /// Tags attached to the server.
    #[serde(default)]
    pub(in crate::scaleway) tags: Vec<String>,
    /// Actions the provider currently permits.
    #[serde(default)]
    pub(in crate::scaleway) allowed_actions: Vec<String>,
    /// Legacy single public IP, still present in some responses.
    #[serde(default)]
    pub(in crate::scaleway) public_ip: Option<PublicIpModel>,
    /// Public IPs attached to the server.
    #[serde(default)]
    pub(in crate::scaleway) public_ips: Vec<PublicIpModel>,
    /// Volumes attached to the server, keyed by index (`"0"` is the root).
    ///
    /// The outer option records whether the provider reported the map at all.
    /// Teardown must not read an absent map as "nothing is attached": a
    /// provider revision that omits the field would then let cleanup delete a
    /// server holding a preserved volume. Non-teardown readers may keep
    /// accepting an absent map, because they do not delete anything based on
    /// it; teardown reads go through
    /// [`Self::attached_volumes`] or `get_server_for_teardown`.
    #[serde(default)]
    pub(in crate::scaleway) volumes: Option<HashMap<String, VolumeModel>>,
}

impl ServerModel {
    /// Reduces the server to the snapshot lifecycle polling reads.
    #[must_use]
    pub(in crate::scaleway) fn snapshot(&self) -> InstanceSnapshot {
        InstanceSnapshot {
            id: InstanceId::from(self.id.clone()),
            state: InstanceState::from(self.state.clone()),
            allowed_actions: self
                .allowed_actions
                .iter()
                .cloned()
                .map(Action::from)
                .collect(),
            public_ip: self.public_ip_address(),
        }
    }

    /// Returns the first parseable public IPv4 address, if any.
    ///
    /// A response may carry IPv6 entries alongside IPv4 ones, and the field
    /// this feeds is documented as IPv4, so each candidate is parsed rather
    /// than merely checked for emptiness. The legacy single-IP field is
    /// consulted after the list.
    #[must_use]
    pub(in crate::scaleway) fn public_ip_address(&self) -> Option<String> {
        self.public_ips
            .iter()
            .chain(self.public_ip.iter())
            .map(|ip| ip.address.trim())
            .find(|address| address.parse::<std::net::Ipv4Addr>().is_ok())
            .map(str::to_owned)
    }

    /// Returns every distinct public IP attached to the server.
    #[must_use]
    pub(in crate::scaleway) fn ip_allocations(&self) -> Vec<&PublicIpModel> {
        let mut seen: Vec<&str> = Vec::new();
        let mut allocations = Vec::new();
        for ip in self.public_ips.iter().chain(self.public_ip.iter()) {
            if ip.id.trim().is_empty() || seen.contains(&ip.id.as_str()) {
                continue;
            }
            seen.push(ip.id.as_str());
            allocations.push(ip);
        }
        allocations
    }

    /// Returns the volume mapped at index `"0"`.
    ///
    /// An absent map has no root volume. A caller that must distinguish "no
    /// root" from "the provider did not report attachments" uses
    /// [`Self::attached_volumes`] instead.
    #[cfg(test)]
    #[must_use]
    pub(in crate::scaleway) fn root_volume(&self) -> Option<&VolumeModel> {
        self.volumes.as_ref()?.get("0")
    }

    /// Returns the attachment map a teardown read requires.
    ///
    /// An omitted map is not evidence that nothing is attached, so teardown
    /// refuses to proceed rather than treating it as empty and deleting a
    /// server that may still hold a preserved volume. An explicit empty map is
    /// valid and means the provider reported no attachments.
    ///
    /// # Errors
    ///
    /// Returns [`ScalewayBackendError::Provider`] when the response carried no
    /// attachment map.
    pub(in crate::scaleway) fn attached_volumes(
        &self,
    ) -> Result<&HashMap<String, VolumeModel>, ScalewayBackendError> {
        self.volumes
            .as_ref()
            .ok_or_else(|| ScalewayBackendError::Provider {
                message: format!(
                    "server {} response omitted the attached-volume map; refusing to treat \
                     the server as detached",
                    self.id
                ),
            })
    }

    /// Reports whether the server carries `tag` exactly.
    #[must_use]
    pub(in crate::scaleway) fn has_tag(&self, tag: &str) -> bool {
        self.tags.iter().any(|existing| existing == tag)
    }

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
}

/// A public IP attached to a server or listed on its own.
#[derive(Clone, Debug, Deserialize)]
pub(in crate::scaleway) struct PublicIpModel {
    /// Provider identifier.
    pub(in crate::scaleway) id: String,
    /// Dotted IPv4 address.
    #[serde(default)]
    pub(in crate::scaleway) address: String,
    /// Whether the provider treats this as a dynamic address.
    #[serde(default)]
    pub(in crate::scaleway) dynamic: bool,
    /// Tags attached to the address.
    #[serde(default)]
    pub(in crate::scaleway) tags: Vec<String>,
    /// Project that owns the address, when the provider reports it.
    #[serde(default, deserialize_with = "super::null_as_default")]
    pub(in crate::scaleway) project: String,
    /// Zone that holds the address, when the provider reports it.
    #[serde(default, deserialize_with = "super::null_as_default")]
    pub(in crate::scaleway) zone: String,
}

/// Response wrapper for a single IP.
#[derive(Clone, Debug, Deserialize)]
pub(in crate::scaleway) struct IpResponse {
    /// The IP object.
    pub(in crate::scaleway) ip: PublicIpModel,
}

/// Response wrapper for an IP list page.
///
/// The field is required: a 200 without `ips` is not evidence that no IP
/// exists, and treating it as an empty list would let cleanup confirm absence
/// from a malformed response. An explicit `{"ips":[]}` stays valid.
#[derive(Clone, Debug, Deserialize)]
pub(in crate::scaleway) struct IpList {
    /// IPs on this page.
    pub(in crate::scaleway) ips: Vec<PublicIpModel>,
}

/// The server reference embedded in a volume object.
#[derive(Clone, Debug, Deserialize)]
pub(in crate::scaleway) struct VolumeServerModel {
    /// Identifier of the server the volume is attached to.
    #[serde(default)]
    pub(in crate::scaleway) id: String,
}

/// The subset of an Instances API volume the lifecycle reads.
#[derive(Clone, Debug, Deserialize)]
pub(in crate::scaleway) struct VolumeModel {
    /// Provider identifier.
    pub(in crate::scaleway) id: String,
    /// Provider volume type, such as `l_ssd` or `b_ssd`.
    #[serde(default, rename = "volume_type")]
    pub(in crate::scaleway) volume_type: String,
    /// Zone that holds the volume.
    #[serde(default)]
    pub(in crate::scaleway) zone: String,
    /// Project that owns the volume, when the response reports it.
    ///
    /// Some responses omit it or send `null`; the request URL and query
    /// already scope the call, so an absent value is accepted. A contradicting
    /// value names a different volume and must be rejected before the
    /// identifier is acted on.
    #[serde(default, deserialize_with = "super::null_as_default")]
    pub(in crate::scaleway) project: String,
    /// Tags attached to the volume.
    #[serde(default)]
    pub(in crate::scaleway) tags: Vec<String>,
    /// Server the volume is attached to, when attached.
    #[serde(default)]
    pub(in crate::scaleway) server: Option<VolumeServerModel>,
}

impl VolumeModel {
    /// Returns the API family that owns this volume.
    #[must_use]
    pub(in crate::scaleway) fn storage_family(&self) -> StorageFamily {
        if self.volume_type.starts_with("sbs") {
            StorageFamily::Block
        } else {
            StorageFamily::Instance
        }
    }
}

/// Response wrapper for a single Instances API volume.
#[derive(Clone, Debug, Deserialize)]
pub(in crate::scaleway) struct InstanceVolumeResponse {
    /// The volume object.
    pub(in crate::scaleway) volume: VolumeModel,
}

/// Response wrapper for an Instances API volume list page.
///
/// `volumes` is required for the same reason as `ServerList::servers`.
#[derive(Clone, Debug, Deserialize)]
pub(in crate::scaleway) struct InstanceVolumeList {
    /// Volumes on this page.
    pub(in crate::scaleway) volumes: Vec<VolumeModel>,
}

/// A Block Storage API volume, which uses a different identifier namespace and
/// status vocabulary from its Instances API counterpart.
#[derive(Clone, Debug, Deserialize)]
pub(in crate::scaleway) struct BlockVolumeModel {
    /// Provider identifier.
    pub(in crate::scaleway) id: String,
    /// Provider status, such as `available` or `in_use`.
    #[serde(default)]
    pub(in crate::scaleway) status: String,
    /// Zone that holds the volume.
    #[serde(default, deserialize_with = "super::null_as_default")]
    pub(in crate::scaleway) zone: String,
    /// Project that owns the volume.
    #[serde(default, deserialize_with = "super::null_as_default")]
    pub(in crate::scaleway) project_id: String,
    /// Tags attached to the volume.
    #[serde(default)]
    pub(in crate::scaleway) tags: Vec<String>,
}

impl BlockVolumeModel {
    /// Reports whether the volume is still attached to an instance.
    #[must_use]
    pub(in crate::scaleway) fn is_in_use(&self) -> bool { self.status == "in_use" }
}

/// Response wrapper for a Block Storage volume list page.
///
/// `volumes` is required for the same reason as `ServerList::servers`.
#[derive(Clone, Debug, Deserialize)]
pub(in crate::scaleway) struct BlockVolumeList {
    /// Volumes on this page.
    pub(in crate::scaleway) volumes: Vec<BlockVolumeModel>,
}

/// Result of checking whether a recorded resource still exists.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(in crate::scaleway) enum Presence<T> {
    /// The provider confirmed the resource still exists.
    Present(T),
    /// A successful, identity-checked listing confirmed the resource is gone.
    ConfirmedAbsent,
}

impl<T> Presence<T> {
    /// Reports whether a successful listing confirmed the resource is gone.
    #[must_use]
    pub(in crate::scaleway) const fn is_absent(&self) -> bool {
        matches!(self, Self::ConfirmedAbsent)
    }
}
