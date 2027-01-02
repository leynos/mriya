//! Cache facts recorded in the run manifest.
//!
//! The manifest stores the cache configuration as domain values so the
//! provenance model never depends on the sync adapter's configuration type.

use serde::{Deserialize, Serialize};

/// Cache configuration the run requested.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CacheRecord {
    /// Retained cache volume the run requested.
    pub volume_id: Option<String>,
    /// Mount path used when the volume is attached.
    pub mount_path: String,
    /// Whether the run requested that build caches be routed into the volume.
    pub route_build_caches: bool,
    /// Whether the run requested that cache subdirectories be created after
    /// mounting.
    pub create_cache_directories: bool,
}

/// Cache facts the recorder stores for one request.
///
/// The recorder accepts this domain value rather than the sync adapter's
/// configuration type, so the provenance model never depends on rsync or SSH
/// settings.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CacheSettings {
    /// Retained cache volume the run requested.
    pub volume_id: Option<String>,
    /// Mount path used when the volume is attached.
    pub mount_path: String,
    /// Whether the run requested that build caches be routed into the volume.
    pub route_build_caches: bool,
    /// Whether the run requested that cache subdirectories be created after
    /// mounting.
    pub create_cache_directories: bool,
}
