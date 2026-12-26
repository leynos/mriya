//! Round-trip and compatibility tests for the on-disk journal schema.
//!
//! The journal is a durable contract: a file written by an earlier build must
//! still decode, and rewriting the same snapshot must produce the same bytes.
//! These cases pin both directions of the DTO conversion so a change to the
//! domain types cannot silently change the format.

use crate::{
    ownership::{
        AllocationScope,
        AllocationTag,
        Disposition,
        LedgerEntry,
        LedgerSnapshot,
        PendingCreate,
        ResourceKind,
        ResourceRef,
        StorageFamily,
        UnaccountedPublicAddress,
    },
    recovery::{JournalRecord, ProcessIdentity},
};

/// A snapshot that exercises every optional field.
fn populated_snapshot() -> LedgerSnapshot {
    LedgerSnapshot {
        allocation: AllocationTag::parse("mriya-alloc-abc123").expect("the tag is valid"),
        scope: AllocationScope::new("fr-par-1", "project"),
        entries: vec![
            LedgerEntry::new(ResourceRef::server("srv-1", "fr-par-1"), Disposition::Owned),
            LedgerEntry::new(
                ResourceRef::instance_volume("vol-1", "fr-par-1"),
                Disposition::Retained,
            ),
            LedgerEntry::new(
                ResourceRef::public_ip("ip-1", "fr-par-1", true),
                Disposition::Borrowed,
            ),
        ],
        outcome_unknown: true,
        pending_create: Some(PendingCreate::Volume),
        format_pending: true,
        format_pending_volume: Some(String::from("vol-1")),
        reported_root_id: Some(String::from("vol-root")),
        attachment_uncertain: Some(String::from("vol-cache")),
        root_unproven: true,
        public_addresses_unaccounted: true,
        unaccounted_public_addresses: vec![
            UnaccountedPublicAddress::identified("ip-2"),
            UnaccountedPublicAddress::unidentified(),
        ],
    }
}

/// A journal written by this build round-trips through JSON unchanged.
#[test]
fn a_journal_round_trips_through_json_to_the_same_snapshot() {
    let snapshot = populated_snapshot();

    let record = JournalRecord::from_snapshot(1, &snapshot);
    let encoded = serde_json::to_string_pretty(&record).expect("the record encodes");
    let decoded: JournalRecord = serde_json::from_str(&encoded).expect("the record decodes");

    assert_eq!(decoded.clone().into_snapshot(), snapshot);
    let reencoded = serde_json::to_string_pretty(&decoded).expect("the record re-encodes");
    assert_eq!(
        encoded, reencoded,
        "rewriting a journal must not reorder it"
    );
}

/// A journal written by an earlier build, with only the required fields,
/// decodes into the defaulted snapshot.
///
/// The JSON here is the historical shape: no `outcome_unknown`,
/// `pending_create`, `format_pending`, `format_pending_volume`, or `owner`.
#[test]
fn a_legacy_journal_without_optional_fields_decodes() {
    let legacy = r#"{
        "version": 1,
        "allocation": "mriya-alloc-legacy",
        "scope": { "zone": "fr-par-1", "project_id": "project" },
        "entries": [
            {
                "resource": {
                    "kind": "instance-volume",
                    "id": "vol-1",
                    "zone": "fr-par-1",
                    "storage_family": "instance"
                },
                "disposition": "retained"
            }
        ]
    }"#;

    let record: JournalRecord = serde_json::from_str(legacy).expect("the legacy journal decodes");

    assert_eq!(record.version, 1);
    assert!(!record.outcome_unknown);
    assert_eq!(record.pending_create, None);
    assert!(!record.format_pending);
    assert_eq!(record.format_pending_volume, None);
    assert_eq!(record.attachment_uncertain, None);
    assert!(!record.root_unproven);
    assert!(!record.public_addresses_unaccounted);
    assert_eq!(record.unaccounted_public_addresses, Vec::new());
    assert_eq!(record.owner, None);

    let snapshot = record.into_snapshot();
    assert_eq!(snapshot.entries.len(), 1);
    let entry = snapshot.entries.first().expect("the entry survives");
    assert_eq!(entry.resource.id(), "vol-1");
    assert_eq!(entry.disposition, Disposition::Retained);
    assert!(!snapshot.root_unproven);
    assert!(!snapshot.public_addresses_unaccounted);
    assert_eq!(snapshot.unaccounted_public_addresses, Vec::new());
}

/// A journal carrying the unproven-root marker records it under its schema
/// name and decodes it back into the snapshot.
#[test]
fn the_unproven_root_marker_is_recorded_in_the_journal() {
    let mut snapshot = populated_snapshot();
    snapshot.root_unproven = true;
    let record = JournalRecord::from_snapshot(1, &snapshot);

    let value = serde_json::to_value(&record).expect("the record encodes");

    assert_eq!(
        value.get("root_unproven"),
        Some(&serde_json::Value::Bool(true))
    );
    let decoded: JournalRecord =
        serde_json::from_value(value).expect("the encoded journal decodes");
    assert!(decoded.root_unproven);
    assert!(decoded.into_snapshot().root_unproven);
}

/// A journal carrying the public-address uncertainty guard records it under
/// its schema name and decodes it back into the snapshot.
#[test]
fn the_public_address_guard_is_recorded_in_the_journal() {
    let mut snapshot = populated_snapshot();
    snapshot.public_addresses_unaccounted = true;
    let record = JournalRecord::from_snapshot(1, &snapshot);

    let value = serde_json::to_value(&record).expect("the record encodes");

    assert_eq!(
        value.get("public_addresses_unaccounted"),
        Some(&serde_json::Value::Bool(true))
    );
    let decoded: JournalRecord =
        serde_json::from_value(value).expect("the encoded journal decodes");
    assert!(decoded.public_addresses_unaccounted);
    assert!(decoded.into_snapshot().public_addresses_unaccounted);
}

/// A journal that records an owner decodes that owner back.
#[test]
fn an_owned_journal_keeps_its_owner() {
    let mut record = JournalRecord::from_snapshot(1, &populated_snapshot());
    record.owner = Some(ProcessIdentity {
        pid: 42,
        start_time: 1234,
    });

    let encoded = serde_json::to_string(&record).expect("the record encodes");
    let decoded: JournalRecord = serde_json::from_str(&encoded).expect("the record decodes");

    assert_eq!(
        decoded.owner,
        Some(ProcessIdentity {
            pid: 42,
            start_time: 1234,
        })
    );
}

/// The schema version lives on the file, not in the domain snapshot.
#[test]
fn the_version_is_carried_by_the_file_only() {
    let snapshot = populated_snapshot();
    let record = JournalRecord::from_snapshot(7, &snapshot);

    assert_eq!(record.version, 7);
    let restored = record.into_snapshot();
    assert_eq!(restored, snapshot);
}

/// The DTO enum leaf types own their encodings, so their encodings are the schema.
///
/// The domain types carry no `serde` derives; these assertions pin the exact
/// on-disk text of the journal DTO types, so renaming a field or a variant
/// fails here instead of silently changing the format.
#[test]
fn the_leaf_encodings_are_pinned() {
    use crate::recovery::{
        JournalAllocationTag,
        JournalDisposition,
        JournalPendingCreate,
        JournalResourceKind,
    };

    for (disposition, encoded) in [
        (JournalDisposition::Owned, "\"owned\""),
        (JournalDisposition::Retained, "\"retained\""),
        (JournalDisposition::Borrowed, "\"borrowed\""),
    ] {
        assert_eq!(
            serde_json::to_string(&disposition).expect("a disposition encodes"),
            encoded,
            "the disposition text is the on-disk schema"
        );
    }

    for (kind, encoded) in [
        (JournalResourceKind::Server, "\"server\""),
        (JournalResourceKind::InstanceVolume, "\"instance-volume\""),
        (JournalResourceKind::BlockVolume, "\"block-volume\""),
        (JournalResourceKind::PublicIp, "\"public-ip\""),
        (JournalResourceKind::Image, "\"image\""),
        (JournalResourceKind::SshKey, "\"ssh-key\""),
    ] {
        assert_eq!(
            serde_json::to_string(&kind).expect("a kind encodes"),
            encoded,
            "the resource-kind text is the on-disk schema"
        );
    }

    assert_eq!(
        serde_json::to_string(&JournalPendingCreate::Volume).expect("a pending create encodes"),
        "\"volume\"",
        "the pending-create text is the on-disk schema"
    );

    // An allocation tag is a bare string, not a wrapped object.
    assert_eq!(
        serde_json::to_string(&JournalAllocationTag::from(
            AllocationTag::parse("mriya-alloc-pinned").expect("a valid tag")
        ))
        .expect("a tag encodes"),
        "\"mriya-alloc-pinned\""
    );
}

/// The DTO resource-reference fields and their omission rules are the schema.
#[test]
fn the_resource_reference_encoding_is_pinned() {
    use crate::recovery::{JournalResourceRef, JournalStorageFamily};

    // A resource reference is an object whose field names are the schema.
    let volume = JournalResourceRef::from(
        ResourceRef::new(ResourceKind::BlockVolume, "vol-1", "fr-par-1")
            .with_storage_family(StorageFamily::Block),
    );
    assert_eq!(
        serde_json::to_value(&volume).expect("a resource ref encodes"),
        serde_json::json!({
            "kind": "block-volume",
            "id": "vol-1",
            "zone": "fr-par-1",
            "storage_family": "block",
        }),
        "the resource-reference fields are the on-disk schema"
    );

    // Optional leaf fields are omitted, not written as null, when absent.
    let server = JournalResourceRef::from(ResourceRef::server("srv-1", "fr-par-1"));
    assert_eq!(
        serde_json::to_value(&server).expect("a server ref encodes"),
        serde_json::json!({ "kind": "server", "id": "srv-1", "zone": "fr-par-1" }),
        "an absent optional field must be omitted"
    );

    // The storage family has the same kebab-case schema as before.
    for (family, encoded) in [
        (JournalStorageFamily::Instance, "\"instance\""),
        (JournalStorageFamily::Block, "\"block\""),
    ] {
        assert_eq!(
            serde_json::to_string(&family).expect("a family encodes"),
            encoded,
            "the storage-family text is the on-disk schema"
        );
    }
}

/// A journal written by the current build decodes to the same snapshot.
#[test]
fn a_current_journal_round_trips_through_dto_conversion() {
    let snapshot = populated_snapshot();
    let record = JournalRecord::from_snapshot(1, &snapshot);
    let encoded = serde_json::to_string_pretty(&record).expect("the record encodes");
    let decoded: JournalRecord = serde_json::from_str(&encoded).expect("the record decodes");
    assert_eq!(decoded.into_snapshot(), snapshot);
}

/// A legacy journal with only required fields decodes and reencodes every
/// pinned value, so no optional field leaks into an older file's rewrite.
#[test]
fn a_legacy_journal_reencodes_without_optional_fields() {
    let legacy = r#"{
        "version": 1,
        "allocation": "mriya-alloc-legacy",
        "scope": { "zone": "fr-par-1", "project_id": "project" },
        "entries": [
            {
                "resource": {
                    "kind": "instance-volume",
                    "id": "vol-1",
                    "zone": "fr-par-1",
                    "storage_family": "instance"
                },
                "disposition": "retained"
            }
        ]
    }"#;
    let record: JournalRecord = serde_json::from_str(legacy).expect("the legacy journal decodes");
    let restored = record.into_snapshot();
    let reencoded = JournalRecord::from_snapshot(1, &restored);
    let value = serde_json::to_value(&reencoded).expect("the record encodes");
    assert_eq!(
        value,
        serde_json::json!({
            "version": 1,
            "allocation": "mriya-alloc-legacy",
            "scope": { "zone": "fr-par-1", "project_id": "project" },
            "entries": [{
                "resource": {
                    "kind": "instance-volume",
                    "id": "vol-1",
                    "zone": "fr-par-1",
                    "storage_family": "instance"
                },
                "disposition": "retained"
            }],
            "outcome_unknown": false,
        }),
        "a rewritten legacy journal must keep the exact legacy shape"
    );
}

/// The legacy journal JSON is the exact text an earlier build wrote.
///
/// Re-encoding the decoded record must reproduce every pinned leaf, so a leaf
/// change that still round-trips within this build still fails here.
#[test]
fn a_decoded_legacy_journal_reencodes_the_pinned_leaf_text() {
    let legacy = r#"{
        "version": 1,
        "allocation": "mriya-alloc-legacy",
        "scope": { "zone": "fr-par-1", "project_id": "project" },
        "entries": [
            {
                "resource": {
                    "kind": "instance-volume",
                    "id": "vol-1",
                    "zone": "fr-par-1",
                    "storage_family": "instance"
                },
                "disposition": "retained"
            }
        ]
    }"#;
    let record: JournalRecord = serde_json::from_str(legacy).expect("the legacy journal decodes");

    let encoded = serde_json::to_value(&record).expect("the record encodes");
    assert_eq!(
        encoded.get("allocation"),
        Some(&json_string("mriya-alloc-legacy"))
    );
    let entry = encoded
        .get("entries")
        .and_then(|entries| entries.get(0))
        .expect("the entry survives");
    assert_eq!(entry.get("disposition"), Some(&json_string("retained")));
    let resource = entry.get("resource").expect("the resource survives");
    assert_eq!(resource.get("kind"), Some(&json_string("instance-volume")));
    assert_eq!(
        resource.get("storage_family"),
        Some(&json_string("instance"))
    );
}

/// Builds the JSON string `value`.
fn json_string(value: &str) -> serde_json::Value { serde_json::Value::String(value.to_owned()) }
