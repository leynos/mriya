//! Types used by the Scaleway janitor.

use std::collections::HashMap;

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
}

/// The volumes attached to one server, split into root and non-root.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(super) struct ServerVolumes {
    /// Identifier of the volume the instance boots from, when reported.
    pub(super) root: Option<String>,
    /// Every other attached volume, in report order.
    pub(super) non_root: Vec<String>,
}

/// Wrapper for the `scw instance server get -o json` payload.
#[derive(Debug, Deserialize)]
pub(super) struct ServerPayload {
    /// The requested server.
    pub(super) server: ServerDetail,
}

/// The subset of a server's detail this sweep reads.
#[derive(Debug, Deserialize)]
pub(super) struct ServerDetail {
    /// Attached volumes keyed by index; absent when the provider sent none.
    #[serde(default)]
    pub(super) volumes: Option<HashMap<String, VolumeRef>>,
}

/// One volume entry on a server detail.
#[derive(Debug, Deserialize)]
pub(super) struct VolumeRef {
    /// Provider identifier of the volume.
    pub(super) id: String,
    /// True for the entry the instance boots from.
    #[serde(default)]
    pub(super) boot: bool,
}
