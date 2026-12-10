//! Types used by the Scaleway janitor.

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
}

/// Scaleway Block Storage volume representation returned by `scw block volume list`.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq)]
pub struct ScwVolume {
    /// Provider identifier of the volume.
    pub(super) id: String,
    /// Zone the volume lives in, needed to address it for deletion.
    pub(super) zone: String,
    /// Tags on the volume; absent in the JSON means none.
    #[serde(default)]
    pub(super) tags: Vec<String>,
    /// Resources the volume is attached to; absent means attachment is
    /// unknown and the volume is not deleted.
    pub(super) references: Option<Vec<ScwVolumeReference>>,
}

/// One resource attached to a Block Storage volume.
#[derive(Clone, Debug, Eq, PartialEq, serde::Deserialize)]
pub(super) struct ScwVolumeReference {
    /// Identifier of the referencing resource, when the CLI reports one.
    #[serde(default)]
    pub(super) product_resource_id: Option<String>,
}

impl ScwVolumeReference {
    /// Returns the resource identifier when it is present and non-blank.
    ///
    /// A reference without an identifier cannot prove which server owns the
    /// volume, so callers treat it as unknown rather than skipping it.
    pub(super) fn resource_id(&self) -> Option<&str> {
        self.product_resource_id
            .as_deref()
            .map(str::trim)
            .filter(|id| !id.is_empty())
    }
}

/// Returns every reference's resource identifier, or `None` when any is
/// missing or blank.
pub(super) fn reference_ids(references: &[ScwVolumeReference]) -> Option<Vec<&str>> {
    references
        .iter()
        .map(ScwVolumeReference::resource_id)
        .collect()
}
