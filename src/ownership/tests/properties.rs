//! Generated ownership values checked against the ledger's invariants.
//!
//! These sampled properties complement the named cases in the sibling test
//! modules: a tag either rejects an arbitrary string or renders back the
//! trimmed value it accepted, and restoring a snapshot round-trips exactly the
//! entries and unknown-outcome flag it carried.

use proptest::prelude::*;

use super::{
    ALLOCATION_TAG_PREFIX,
    AllocationScope,
    AllocationTag,
    Disposition,
    LedgerEntry,
    LedgerSnapshot,
    ResourceLedger,
    ResourceRef,
};

/// Generates a tag with the accepted prefix and one safe filename component.
fn valid_tag() -> impl Strategy<Value = AllocationTag> {
    "[A-Za-z0-9_-]{1,64}".prop_map(|suffix| {
        AllocationTag::parse(&format!("{ALLOCATION_TAG_PREFIX}{suffix}"))
            .expect("the generated suffix is a valid tag")
    })
}

/// Generates one provider resource reference of an arbitrary kind.
fn resource_ref() -> impl Strategy<Value = ResourceRef> {
    (0u8..6, "[a-z0-9-]{1,12}", "[a-z0-9]{1,8}", any::<bool>()).prop_map(
        |(kind, id, zone, is_dynamic)| match kind {
            0 => ResourceRef::server(id, zone),
            1 => ResourceRef::instance_volume(id, zone),
            2 => ResourceRef::block_volume(id, zone),
            3 => ResourceRef::public_ip(id, zone, is_dynamic),
            4 => ResourceRef::image(id, zone),
            _ => ResourceRef::ssh_key(id, zone),
        },
    )
}

/// Generates one ownership disposition.
fn disposition() -> impl Strategy<Value = Disposition> {
    prop_oneof![
        Just(Disposition::Owned),
        Just(Disposition::Retained),
        Just(Disposition::Borrowed),
    ]
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(64))]

    /// An accepted tag renders exactly the trimmed value it accepted, and
    /// parsing that rendering yields the same tag.
    #[test]
    fn parsing_a_tag_round_trips_through_display(value in any::<String>()) {
        if let Some(tag) = AllocationTag::parse(&value) {
            // `parse` trims surrounding whitespace, so the round trip is
            // against the accepted value rather than the raw input.
            prop_assert_eq!(tag.to_string(), value.trim());
            prop_assert_eq!(
                AllocationTag::parse(&tag.to_string()),
                Some(tag),
            );
        }
    }

    /// A tag built from an accepted suffix survives a display-and-parse round
    /// trip unchanged.
    #[test]
    fn a_valid_tag_round_trips_through_display(tag in valid_tag()) {
        prop_assert_eq!(
            AllocationTag::parse(&tag.to_string()),
            Some(tag),
        );
    }

    /// Restoring a snapshot reproduces its entries and unknown-outcome flag.
    #[test]
    fn restoring_a_snapshot_preserves_its_records(
        entries in prop::collection::vec((resource_ref(), disposition()), 0..8),
        outcome_unknown in any::<bool>(),
    ) {
        let ledger = ResourceLedger::in_memory(AllocationScope::new("zone", "project"));
        let recorded: Vec<LedgerEntry> = entries
            .into_iter()
            .map(|(resource, disposition)| LedgerEntry::new(resource, disposition))
            .collect();
        let snapshot = LedgerSnapshot {
            allocation: ledger.tag(),
            scope: ledger.scope(),
            entries: recorded.clone(),
            outcome_unknown,
            pending_create: None,
            format_pending: false,
            format_pending_volume: None,
            reported_root_id: None,
            attachment_uncertain: None,
            root_unproven: false,
            public_addresses_unaccounted: false,
            unaccounted_public_addresses: Vec::new(),
        };

        ledger
            .restore_snapshot(snapshot)
            .expect("the in-memory ledger persists");

        prop_assert_eq!(ledger.entries(), recorded);
        prop_assert_eq!(ledger.has_unknown_outcome(), outcome_unknown);
    }
}
