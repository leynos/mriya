//! Unit tests for rebuilding the replacement attachment map during detach.

use std::collections::HashMap;

use super::confirmed_attachment_map;
use crate::{
    ownership::{
        AllocationScope,
        Disposition,
        ResourceKind,
        ResourceLedger,
        ResourceRef,
        StorageFamily,
    },
    recovery::JournalResourceRef,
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

/// An owned Block volume whose ledger record omitted `storage_family` still
/// keeps `sbs_volume` when the refreshed response also omits `volume_type`.
///
/// Older journals can carry a `block-volume` record without the optional
/// family field. Deriving the family from the recorded kind keeps the root
/// in the replacement map with the type the provider requires, while the
/// retained cache beside it stays excluded so its PATCH detaches it.
#[test]
fn an_owned_block_record_without_family_keeps_sbs_volume_beside_a_retained_cache() {
    let ledger = ResourceLedger::in_memory(AllocationScope::new("zone", "proj"));
    ledger
        .record(
            ResourceRef::new(ResourceKind::BlockVolume, "vol-root", "zone"),
            Disposition::Owned,
        )
        .expect("the in-memory ledger records the root");
    ledger
        .record(
            ResourceRef::new(ResourceKind::BlockVolume, "vol-cache", "zone"),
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

/// A journal record that omitted `storage_family` decodes as the same
/// Block kind, so the kind fallback covers replayed recovery too.
#[test]
fn a_decoded_block_record_without_family_derives_the_block_family() {
    let decoded: JournalResourceRef =
        serde_json::from_str(r#"{"kind":"block-volume","id":"vol-root","zone":"zone"}"#)
            .expect("an older journal record decodes");
    let resource = ResourceRef::from(decoded);

    assert_eq!(resource.kind(), ResourceKind::BlockVolume);
    assert_eq!(resource.storage_family(), None);

    let ledger = ResourceLedger::in_memory(AllocationScope::new("zone", "proj"));
    ledger
        .record(resource, Disposition::Owned)
        .expect("the decoded record is accepted");
    let attachments = HashMap::from([(String::from("0"), volume("vol-root", ""))]);

    let map = confirmed_attachment_map(&attachments, &ledger, "zone");

    let root = map.get("0").expect("the decoded root must be kept");
    assert_eq!(root.volume_type.as_deref(), Some("sbs_volume"));
}

/// A local owned volume record without family metadata stays an Instances
/// volume and omits `volume_type`, even when the refreshed type is absent.
#[test]
fn a_local_record_without_family_metadata_omits_volume_type() {
    let ledger = ResourceLedger::in_memory(AllocationScope::new("zone", "proj"));
    ledger
        .record(
            ResourceRef::new(ResourceKind::InstanceVolume, "vol-root", "zone"),
            Disposition::Owned,
        )
        .expect("the in-memory ledger records the root");
    let attachments = HashMap::from([(String::from("0"), volume("vol-root", ""))]);

    let map = confirmed_attachment_map(&attachments, &ledger, "zone");

    let root = map.get("0").expect("the owned root must be kept");
    assert_eq!(root.volume_type, None);
    assert_eq!(
        super::recorded_family(&ResourceRef::new(
            ResourceKind::InstanceVolume,
            "vol-root",
            "zone"
        )),
        StorageFamily::Instance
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
