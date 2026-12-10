//! Volume attachment payloads and server volume-map verification.
//!
//! Scaleway attaches a Block Storage volume to a server through the dedicated
//! `attach-volume` endpoint. Each request names one volume, so the provider
//! keeps the rest of the server's volume map. The response still carries the
//! complete map, and Mriya verifies it: the root entry and every unrelated
//! entry must survive, and the cache entry must be present with the
//! `sbs_volume` type. Detachment verifies the inverse.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

/// Provider volume type used when attaching a Block Storage volume.
pub(crate) const SBS_VOLUME_TYPE: &str = "sbs_volume";

/// Request body for the attach-volume endpoint.
///
/// # Examples
///
/// ```ignore
/// let json = serde_json::to_value(AttachServerVolumeRequest::new("vol-1"))?;
/// assert_eq!(json, serde_json::json!({"volume_id": "vol-1", "volume_type": "sbs_volume"}));
/// ```
#[derive(Clone, Debug, Serialize)]
pub(crate) struct AttachServerVolumeRequest<'a> {
    /// Volume identifier to attach.
    pub(crate) volume_id: &'a str,
    /// Provider volume type; always `sbs_volume` here.
    pub(crate) volume_type: &'static str,
}

impl<'a> AttachServerVolumeRequest<'a> {
    /// Builds the request for `volume_id`.
    pub(crate) const fn new(volume_id: &'a str) -> Self {
        Self {
            volume_id,
            volume_type: SBS_VOLUME_TYPE,
        }
    }
}

/// Request body for the detach-volume endpoint.
#[derive(Clone, Debug, Serialize)]
pub(crate) struct DetachServerVolumeRequest<'a> {
    /// Volume identifier to detach.
    pub(crate) volume_id: &'a str,
}

/// Response wrapper shared by the attach and detach endpoints.
#[derive(Clone, Debug, Deserialize)]
pub(crate) struct ServerVolumesResponse {
    /// Server carrying the resulting volume map.
    pub(crate) server: ServerVolumesBody,
}

/// Server fields read from the attach or detach response.
#[derive(Clone, Debug, Deserialize)]
pub(crate) struct ServerVolumesBody {
    /// Volume map keyed by index, with `"0"` holding the root volume.
    #[serde(default)]
    pub(crate) volumes: ServerVolumeMap,
}

/// Server volume map keyed by index.
pub(crate) type ServerVolumeMap = BTreeMap<String, ServerVolumeEntry>;

/// One entry in a server's volume map.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq)]
pub(crate) struct ServerVolumeEntry {
    /// Provider volume identifier.
    pub(crate) id: String,
    /// Provider volume type, absent in some abbreviated payloads.
    #[serde(default)]
    pub(crate) volume_type: Option<String>,
}

/// Snapshot of the volume map taken before an attachment.
pub(crate) type ExpectedVolumeMap = BTreeMap<String, ServerVolumeEntry>;

/// Reports whether index `"0"` names a non-blank root other than the cache.
///
/// Both the pre-attachment baseline and the pre-detachment baseline require
/// this entry. A boot-flagged volume at another index is not usable: the
/// detach response check requires index `"0"` to survive, so accepting another
/// index would attach a cache that a later teardown cannot safely detach.
pub(crate) fn has_usable_root(volumes: &ServerVolumeMap, volume_id: &str) -> bool {
    volumes
        .get("0")
        .is_some_and(|root| !root.id.trim().is_empty() && root.id != volume_id)
}

/// Verifies that an attachment added the cache without disturbing the map.
///
/// # Errors
///
/// Returns a human-readable description of the first violated invariant: a
/// missing or changed expected entry, a missing cache entry, or a cache entry
/// that is not typed `sbs_volume`.
///
/// # Examples
///
/// ```ignore
/// let expected = expected_map(&server);
/// let returned = response.server.volumes;
/// verify_attached(&returned, "vol-cache", &expected)?;
/// ```
pub(crate) fn verify_attached(
    returned: &ServerVolumeMap,
    volume_id: &str,
    expected: &ExpectedVolumeMap,
) -> Result<(), String> {
    verify_expected_entries(returned, expected)?;
    verify_cache_entry(returned, volume_id)
}

/// Verifies that every pre-attachment entry survives unchanged.
fn verify_expected_entries(
    returned: &ServerVolumeMap,
    expected: &ExpectedVolumeMap,
) -> Result<(), String> {
    for (index, before) in expected {
        let Some(after) = returned.get(index) else {
            return Err(format!(
                "volume index {index} ({}) disappeared after attachment",
                before.id
            ));
        };
        if after.id != before.id {
            return Err(format!(
                "volume index {index} changed from {} to {}",
                before.id, after.id
            ));
        }
        verify_entry_type(index, before, after)?;
    }
    Ok(())
}

/// Rejects a preserved entry whose reported type differs from the recorded one.
fn verify_entry_type(
    index: &str,
    before: &ServerVolumeEntry,
    after: &ServerVolumeEntry,
) -> Result<(), String> {
    match (&before.volume_type, &after.volume_type) {
        (Some(expected), Some(actual)) if expected != actual => Err(format!(
            "volume index {index} ({}) changed type from {expected} to {actual}",
            before.id
        )),
        _ => Ok(()),
    }
}

/// Verifies that the cache is present once, off the root index, and typed SBS.
fn verify_cache_entry(returned: &ServerVolumeMap, volume_id: &str) -> Result<(), String> {
    let mut matches = returned.iter().filter(|(_, entry)| entry.id == volume_id);
    let Some((index, entry)) = matches.next() else {
        return Err(format!(
            "cache volume {volume_id} is absent from the returned volume map"
        ));
    };
    if matches.next().is_some() {
        return Err(format!(
            "cache volume {volume_id} appears at more than one volume index"
        ));
    }
    if index.as_str() == "0" {
        return Err(String::from(
            "cache volume was attached at the root index \"0\"",
        ));
    }
    match entry.volume_type.as_deref() {
        Some(SBS_VOLUME_TYPE) => Ok(()),
        Some(other) => Err(format!(
            "cache volume {volume_id} was attached as '{other}', not '{SBS_VOLUME_TYPE}'"
        )),
        None => Err(format!(
            "cache volume {volume_id} was attached without a volume type"
        )),
    }
}

/// Verifies that a detachment removed the cache and kept the rest of the map.
///
/// # Errors
///
/// Returns a human-readable description when the cache is still present, when
/// the root is missing, or when an unrelated entry changed or disappeared.
///
/// # Examples
///
/// ```ignore
/// let expected = expected_map(&instance);
/// verify_detached(&response.server.volumes, "vol-cache", &expected)?;
/// ```
pub(crate) fn verify_detached(
    returned: &ServerVolumeMap,
    volume_id: &str,
    expected: &ExpectedVolumeMap,
) -> Result<(), String> {
    verify_cache_removed(returned, volume_id)?;
    verify_surviving_entries(returned, expected, volume_id)?;
    verify_root_present(returned)
}

/// Rejects a detachment response that still contains the cache entry.
fn verify_cache_removed(returned: &ServerVolumeMap, volume_id: &str) -> Result<(), String> {
    if returned.values().any(|entry| entry.id == volume_id) {
        return Err(format!(
            "cache volume {volume_id} is still present after detachment"
        ));
    }
    Ok(())
}

/// Verifies that every unrelated entry survives the detachment unchanged.
fn verify_surviving_entries(
    returned: &ServerVolumeMap,
    expected: &ExpectedVolumeMap,
    volume_id: &str,
) -> Result<(), String> {
    for (index, before) in expected {
        if before.id == volume_id {
            continue;
        }
        let Some(after) = returned.get(index) else {
            return Err(if index.as_str() == "0" {
                String::from("root volume is missing from the map after detachment")
            } else {
                format!(
                    "volume index {index} ({}) disappeared after detachment",
                    before.id
                )
            });
        };
        if after.id != before.id {
            return Err(format!(
                "volume index {index} changed from {} to {} during detachment",
                before.id, after.id
            ));
        }
        verify_entry_type(index, before, after)?;
    }
    Ok(())
}

/// Verifies that the returned map still has a non-blank root entry.
fn verify_root_present(returned: &ServerVolumeMap) -> Result<(), String> {
    match returned.get("0") {
        Some(root) if !root.id.trim().is_empty() => Ok(()),
        Some(_) => Err(String::from(
            "root volume identifier is blank after detachment",
        )),
        None => Err(String::from(
            "root volume is missing from the map after detachment",
        )),
    }
}

#[cfg(test)]
mod property_tests {
    //! Property tests for the attachment and detachment map checks.
    //!
    //! Each property states the documented invariant independently and then
    //! asserts the verifier agrees with it. The generator includes a known
    //! good map so the accepted branch is reachable, and mutating one aspect
    //! at a time ensures every rejection has a producing case.

    use proptest::prelude::*;

    use super::{
        ExpectedVolumeMap,
        SBS_VOLUME_TYPE,
        ServerVolumeEntry,
        ServerVolumeMap,
        verify_attached,
        verify_detached,
    };

    const CACHE: &str = "cache-id";
    const ROOT: &str = "root-id";

    /// Builds one map entry.
    fn entry(id: &str, volume_type: Option<&str>) -> ServerVolumeEntry {
        ServerVolumeEntry {
            id: id.to_owned(),
            volume_type: volume_type.map(str::to_owned),
        }
    }

    /// The pre-attachment baseline: only the root at index `0`.
    fn expected() -> ExpectedVolumeMap {
        ExpectedVolumeMap::from([(String::from("0"), entry(ROOT, Some("sbs_volume")))])
    }

    proptest! {
        /// Acceptance matches three independent conditions exactly.
        #[test]
        fn attachment_acceptance_matches_the_documented_invariants(
            root_changed in any::<bool>(),
            root_missing in any::<bool>(),
            duplicate_cache in any::<bool>(),
            cache_type in prop::option::of("[a-z_]{1,12}"),
        ) {
            let mut returned = ServerVolumeMap::new();
            if !root_missing {
                let id = if root_changed { "other-root" } else { ROOT };
                returned.insert(String::from("0"), entry(id, Some("sbs_volume")));
            }
            returned.insert(
                String::from("1"),
                entry(CACHE, cache_type.as_deref()),
            );
            if duplicate_cache {
                returned.insert(String::from("2"), entry(CACHE, cache_type.as_deref()));
            }

            let should_accept = !root_changed
                && !root_missing
                && !duplicate_cache
                && cache_type.as_deref() == Some(SBS_VOLUME_TYPE);
            prop_assert_eq!(
                verify_attached(&returned, CACHE, &expected()).is_ok(),
                should_accept,
                "returned {:?}",
                returned
            );
        }

        /// Detachment acceptance matches the surviving-map rules exactly.
        #[test]
        fn detachment_acceptance_matches_the_documented_invariants(
            cache_survives in any::<bool>(),
            root_changed in any::<bool>(),
            root_missing in any::<bool>(),
        ) {
            let mut returned = ServerVolumeMap::new();
            if !root_missing {
                let id = if root_changed { "other-root" } else { ROOT };
                returned.insert(String::from("0"), entry(id, Some("sbs_volume")));
            }
            if cache_survives {
                returned.insert(String::from("1"), entry(CACHE, Some(SBS_VOLUME_TYPE)));
            }

            let should_accept = !cache_survives && !root_changed && !root_missing;
            prop_assert_eq!(
                verify_detached(&returned, CACHE, &expected()).is_ok(),
                should_accept,
                "returned {:?}",
                returned
            );
        }
    }
}
