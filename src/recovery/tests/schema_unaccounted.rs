//! Schema coverage for recorded unaccounted public-address entries.
//!
//! The journal must persist every unaccounted public address as a tagged
//! entry and decode it back to the domain snapshot without changing a legacy
//! journal that carries no entries.

use crate::{
    ownership::{
        AllocationScope,
        AllocationTag,
        Disposition,
        LedgerEntry,
        LedgerSnapshot,
        PendingCreate,
        ResourceRef,
        UnaccountedPublicAddress,
    },
    recovery::JournalRecord,
};

/// A snapshot that carries both unaccounted address shapes.
fn populated_snapshot() -> LedgerSnapshot {
    LedgerSnapshot {
        allocation: AllocationTag::parse("mriya-alloc-abc123").expect("the tag is valid"),
        scope: AllocationScope::new("fr-par-1", "project"),
        entries: vec![LedgerEntry::new(
            ResourceRef::server("srv-1", "fr-par-1"),
            Disposition::Owned,
        )],
        outcome_unknown: true,
        pending_create: Some(PendingCreate::Volume),
        format_pending: false,
        format_pending_volume: None,
        reported_root_id: None,
        attachment_uncertain: None,
        root_unproven: false,
        public_addresses_unaccounted: true,
        unaccounted_public_addresses: vec![
            UnaccountedPublicAddress::identified("ip-2"),
            UnaccountedPublicAddress::unidentified(),
            UnaccountedPublicAddress::unknown_count(),
        ],
    }
}

/// Scenario: a journal carries unaccounted public-address entries.
///
/// Invariant: each entry round-trips through the tagged wire shape and the
/// snapshot is unchanged.
#[test]
fn the_unaccounted_address_entries_are_recorded_in_the_journal() {
    use crate::recovery::JournalUnaccountedAddress;

    let snapshot = populated_snapshot();
    let record = JournalRecord::from_snapshot(1, &snapshot);

    let value = serde_json::to_value(&record).expect("the record encodes");
    assert_eq!(
        value.get("unaccounted_public_addresses"),
        Some(&serde_json::json!([
            {"kind": "identified", "id": "ip-2"},
            {"kind": "unidentified"},
            {"kind": "unknown-count"}
        ])),
        "the unaccounted address entries are the on-disk schema"
    );
    assert_eq!(
        serde_json::to_string(&JournalUnaccountedAddress::Unidentified)
            .expect("an unidentified entry encodes"),
        r#"{"kind":"unidentified"}"#
    );
    assert_eq!(
        serde_json::to_string(&JournalUnaccountedAddress::UnknownCount)
            .expect("an unknown-count entry encodes"),
        r#"{"kind":"unknown-count"}"#
    );
    let decoded: JournalRecord =
        serde_json::from_value(value).expect("the encoded journal decodes");
    assert_eq!(decoded.into_snapshot(), snapshot);
}
