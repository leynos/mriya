//! Types used by the Scaleway janitor.

use std::collections::BTreeMap;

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
