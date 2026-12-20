//! Unit tests for rebuilding the replacement attachment map during detach.

use std::collections::HashMap;

use super::confirmed_attachment_map;
use crate::{
    ownership::{AllocationScope, Disposition, ResourceLedger, ResourceRef},
    scaleway::lifecycle::models::VolumeModel,
};

/// Builds a volume response with the fields the attachment map reads.
fn volume(id: &str, volume_type: &str) -> VolumeModel {
    VolumeModel {
        id: id.to_owned(),
        volume_type: volume_type.to_owned(),
        zone: String::from("zone"),
        project: String::from("proj"),
        tags: Vec::new(),
        server: None,
    }
}

/// An owned SBS root whose refreshed response omits `volume_type` keeps the
/// Block family recorded in the ledger, while a retained cache is left out of
/// the replacement map so the PATCH detaches it.
#[test]
fn an_untyped_sbs_root_keeps_its_recorded_family_beside_a_retained_cache() {
    let ledger = ResourceLedger::in_memory(AllocationScope::new("zone", "proj"));
    ledger
        .record(
            ResourceRef::block_volume("vol-root", "zone"),
            Disposition::Owned,
        )
        .expect("the in-memory ledger records the root");
    ledger
        .record(
            ResourceRef::block_volume("vol-cache", "zone"),
            Disposition::Retained,
        )
        .expect("the in-memory ledger records the retained cache");
    let attachments = HashMap::from([
        (String::from("0"), volume("vol-root", "")),
        (String::from("1"), volume("vol-cache", "")),
    ]);

    let map = confirmed_attachment_map(&attachments, &ledger, "zone");

    assert_eq!(map.len(), 1, "{map:?}");
    let root = map.get("0").expect("the owned root must be kept");
    assert!(root.boot);
    assert_eq!(root.volume_type.as_deref(), Some("sbs_volume"));
    assert!(
        !map.contains_key("1"),
        "the retained cache must be detached, not kept: {map:?}"
    );
}

/// A local owned root stays without `volume_type`, as the Instances API
/// requires for non-Block Storage entries.
#[test]
fn a_local_owned_root_keeps_no_volume_type() {
    let ledger = ResourceLedger::in_memory(AllocationScope::new("zone", "proj"));
    ledger
        .record(
            ResourceRef::instance_volume("vol-root", "zone"),
            Disposition::Owned,
        )
        .expect("the in-memory ledger records the root");
    let attachments = HashMap::from([(String::from("0"), volume("vol-root", "l_ssd"))]);

    let map = confirmed_attachment_map(&attachments, &ledger, "zone");

    let root = map.get("0").expect("the owned root must be kept");
    assert!(root.boot);
    assert_eq!(root.volume_type, None);
}
