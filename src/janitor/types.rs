//! Types used by the Scaleway janitor.
//!
//! This module holds the deserializable Scaleway resource shapes and the
//! janitor's small typed values. They let `src/janitor/` parse `scw` JSON output
//! without leaking raw provider payloads through the sweep logic.

use std::collections::{BTreeMap, HashMap};

use serde::Deserialize;

/// Scaleway instance server representation returned by `scw instance server list`.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq)]
pub struct ScwServer {
    /// Provider identifier of the server.
    pub(super) id: String,
    /// Zone the server lives in, needed to address it for deletion.
    pub(super) zone: String,
    /// Tags on the server; absent in the JSON means none.
    #[serde(default)]
    pub(super) tags: Vec<String>,
    /// Lifecycle state the provider reported, such as `running` or `stopped`.
    ///
    /// Absent means unknown, which is treated as still needing a stop.
    #[serde(default)]
    pub(super) state: Option<String>,
    /// Volumes attached to the server, keyed by the provider's index.
    ///
    /// Index `"0"` is the root volume, which carries no tag of its own and so
    /// is invisible to a tag-based sweep once its server is deleted.
    #[serde(default)]
    pub(super) volumes: BTreeMap<String, ScwVolume>,
}

/// Scaleway volume representation returned by the Instances and Block Storage
/// list commands.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq)]
pub struct ScwVolume {
    /// Provider identifier of the volume.
    pub(super) id: String,
    /// Zone the volume lives in, needed to address it for deletion.
    #[serde(default)]
    pub(super) zone: String,
    /// Tags on the volume; absent in the JSON means none.
    #[serde(default)]
    pub(super) tags: Vec<String>,
    /// Provider volume type, such as `l_ssd` or `sbs_volume`.
    ///
    /// Absent in the tagging fixtures and in the Block Storage list response;
    /// a missing type is treated as the Instances API family.
    #[serde(default)]
    pub(super) volume_type: Option<String>,
}

impl ScwVolume {
    /// Reports whether the volume belongs to the Block Storage API family.
    ///
    /// An SBS root is invisible to the Instances API volume inventory, so the
    /// janitor must delete it through the Block Storage path instead.
    pub(super) fn is_block_storage(&self) -> bool {
        self.volume_type.as_deref() == Some("sbs_volume")
    }
}

/// Returns the zone an attached volume lives in.
///
/// An attached volume lives in its server's zone, so the server's zone is used
/// when the volume object omits its own.
pub(super) fn boot_volume_zone(volume: &ScwVolume, server: &ScwServer) -> String {
    if volume.zone.trim().is_empty() {
        server.zone.clone()
    } else {
        volume.zone.clone()
    }
}

/// Which provider API addresses a root volume.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(super) enum RootKind {
    /// The instance-volume API.
    Local,
    /// The Block Storage API, also used when the type is unknown.
    #[default]
    Block,
}

/// The volumes attached to one server, split into root and non-root.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(super) struct ServerVolumes {
    /// Identifier of the volume the instance boots from, when reported.
    pub(super) root: Option<String>,
    /// API that addresses the boot volume, when its type was reported.
    pub(super) root_type: Option<RootKind>,
    /// Every other attached volume, in report order.
    pub(super) non_root: Vec<String>,
}

/// The wrapped API shape of a server-detail response.
#[derive(Debug, Deserialize)]
pub(super) struct WrappedServer {
    /// The requested server.
    pub(super) server: ServerDetail,
}

/// The subset of a server's detail this sweep reads.
#[derive(Debug, Deserialize)]
pub(super) struct ServerDetail {
    /// Attached volumes.
    ///
    /// Kept optional so an absent field can be refused rather than read as an
    /// empty inventory; `None` means the provider said nothing about
    /// attachments, which the sweep treats as an error. The CLI emits the
    /// capitalized `Volumes` key in some releases; both spellings are
    /// accepted so a routine sweep cannot silently skip cache detachment.
    #[serde(default, alias = "Volumes")]
    pub(super) volumes: Option<VolumeSet>,
}

/// Attached volumes as either a keyed map or a list.
#[derive(Debug, Deserialize)]
#[serde(untagged)]
pub(super) enum VolumeSet {
    /// The API's keyed-by-index representation.
    Map(HashMap<String, VolumeRef>),
    /// The CLI's list representation.
    List(Vec<VolumeRef>),
}

/// One volume entry on a server detail.
#[derive(Debug, Deserialize)]
pub(super) struct VolumeRef {
    /// Provider identifier of the volume.
    pub(super) id: String,
    /// Provider volume type, when reported.
    #[serde(default)]
    pub(super) volume_type: Option<String>,
    /// True for the entry the instance boots from.
    #[serde(default)]
    pub(super) boot: bool,
}
