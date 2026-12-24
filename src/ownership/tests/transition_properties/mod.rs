//! Generated ledger operation sequences checked against a small model.
//!
//! Each case applies a bounded sequence of ledger operations to a ledger backed
//! by a recording sink that fails on a generated subset of writes. After every
//! step the real ledger's in-memory snapshot, its durable view, and the sink's
//! last accepted snapshot must agree with the model. Guarded markers must roll
//! back in memory when their write fails, unguarded durable mutators keep their
//! in-memory change while the durable view stays unchanged, and tolerant
//! mutators collect a warning instead of surfacing the error.

use std::sync::Arc;

use proptest::prelude::*;

use super::{RecordingSink, scope};
use crate::ownership::{
    AllocationScope,
    AllocationTag,
    Disposition,
    LedgerEntry,
    LedgerSnapshot,
    PendingCreate,
    ResourceLedger,
    ResourceRef,
    UnaccountedPublicAddress,
};

mod ops;
mod transitions;

use ops::ledger_op;
use transitions::apply_operation;

/// Number of generated resources the sequences may address.
const RESOURCE_COUNT: u8 = 4;

/// Generates a resource identifier for one generated index.
fn id(index: u8) -> String { format!("vol-{index}") }

/// Builds one instance-volume resource for a generated index.
fn resource(index: u8) -> ResourceRef { ResourceRef::instance_volume(id(index), "fr-par-1") }

/// Generates a valid resource index.
fn index() -> impl Strategy<Value = u8> { 0u8..RESOURCE_COUNT }

/// Generates a valid disposition selector.
fn disposition_selector() -> impl Strategy<Value = u8> { 0u8..3 }

/// Maps a selector to a disposition.
fn disposition(selector: u8) -> Disposition {
    match selector {
        0 => Disposition::Owned,
        1 => Disposition::Retained,
        _ => Disposition::Borrowed,
    }
}

/// Maps a selector to a pending-create marker.
fn pending_kind(selector: u8) -> PendingCreate {
    if selector == 0 {
        PendingCreate::Server
    } else {
        PendingCreate::Volume
    }
}

/// Builds the entries selected by a four-bit mask.
fn entries_from_mask(mask: u8, disposition: Disposition) -> Vec<LedgerEntry> {
    (0..RESOURCE_COUNT)
        .filter(|index| mask & (1u8 << index) != 0)
        .map(|index| LedgerEntry::new(resource(index), disposition))
        .collect()
}

/// Model of the ledger state and the last snapshot the sink accepted.
#[expect(
    clippy::struct_excessive_bools,
    reason = "the model mirrors the ledger's independent uncertainty flags"
)]
struct Model {
    /// Allocation tag the snapshots carry.
    allocation: AllocationTag,
    /// Allocation scope the snapshots carry.
    scope: AllocationScope,
    /// Initial empty snapshot, used before the sink accepts any write.
    initial: LedgerSnapshot,
    /// Expected in-memory entries.
    entries: Vec<LedgerEntry>,
    /// Expected unknown-outcome flag.
    outcome_unknown: bool,
    /// Expected pending-create marker.
    pending_create: Option<PendingCreate>,
    /// Expected format marker flag.
    format_pending: bool,
    /// Expected format marker volume.
    format_pending_volume: Option<String>,
    /// Expected reported root identifier.
    reported_root_id: Option<String>,
    /// Expected uncertain attachment volume.
    attachment_uncertain: Option<String>,
    /// Expected unproven-root flag.
    root_unproven: bool,
    /// Expected public-address uncertainty guard.
    public_addresses_unaccounted: bool,
    /// Expected unresolved unaccounted public-address entries.
    unaccounted_public_addresses: Vec<UnaccountedPublicAddress>,
    /// Last snapshot the sink accepted.
    durable: LedgerSnapshot,
    /// Number of warnings the ledger should have collected.
    warnings: usize,
    /// Number of times the sink's clear was called.
    clears: u32,
}

impl Model {
    /// Builds the model for a fresh ledger.
    fn new(ledger: &ResourceLedger) -> Self {
        let allocation = ledger.tag();
        let scope = ledger.scope();
        let initial = LedgerSnapshot {
            allocation: allocation.clone(),
            scope: scope.clone(),
            entries: Vec::new(),
            outcome_unknown: false,
            pending_create: None,
            format_pending: false,
            format_pending_volume: None,
            reported_root_id: None,
            attachment_uncertain: None,
            root_unproven: false,
            public_addresses_unaccounted: false,
            unaccounted_public_addresses: Vec::new(),
        };
        Self {
            allocation,
            scope,
            initial: initial.clone(),
            entries: Vec::new(),
            outcome_unknown: false,
            pending_create: None,
            format_pending: false,
            format_pending_volume: None,
            reported_root_id: None,
            attachment_uncertain: None,
            root_unproven: false,
            public_addresses_unaccounted: false,
            unaccounted_public_addresses: Vec::new(),
            durable: initial,
            warnings: 0,
            clears: 0,
        }
    }

    /// Builds the snapshot of the expected in-memory state.
    fn snapshot(&self) -> LedgerSnapshot {
        LedgerSnapshot {
            allocation: self.allocation.clone(),
            scope: self.scope.clone(),
            entries: self.entries.clone(),
            outcome_unknown: self.outcome_unknown,
            pending_create: self.pending_create,
            format_pending: self.format_pending,
            format_pending_volume: self.format_pending_volume.clone(),
            reported_root_id: self.reported_root_id.clone(),
            attachment_uncertain: self.attachment_uncertain.clone(),
            root_unproven: self.root_unproven,
            public_addresses_unaccounted: self.public_addresses_unaccounted,
            unaccounted_public_addresses: self.unaccounted_public_addresses.clone(),
        }
    }

    /// Mirrors the ledger's in-memory upsert rule.
    fn upsert(&mut self, resource: ResourceRef, disposition: Disposition) {
        if let Some(existing) = self
            .entries
            .iter_mut()
            .find(|entry| entry.resource.matches(resource.kind(), resource.id()))
        {
            existing.resource = resource;
            existing.disposition = disposition;
        } else {
            self.entries.push(LedgerEntry::new(resource, disposition));
        }
    }

    /// Applies a restored snapshot to the expected in-memory state.
    fn restore(&mut self, restored: &LedgerSnapshot) {
        self.entries.clone_from(&restored.entries);
        self.outcome_unknown = restored.outcome_unknown;
        self.pending_create = restored.pending_create;
        self.format_pending = restored.format_pending;
        self.format_pending_volume
            .clone_from(&restored.format_pending_volume);
        self.reported_root_id.clone_from(&restored.reported_root_id);
        self.attachment_uncertain
            .clone_from(&restored.attachment_uncertain);
        self.root_unproven = restored.root_unproven;
        self.public_addresses_unaccounted = restored.public_addresses_unaccounted
            || !restored.unaccounted_public_addresses.is_empty();
        let mut unaccounted: Vec<UnaccountedPublicAddress> = restored
            .unaccounted_public_addresses
            .iter()
            .cloned()
            .map(|entry| match entry {
                UnaccountedPublicAddress::Unidentified => UnaccountedPublicAddress::UnknownCount,
                other => other,
            })
            .collect();
        if restored.public_addresses_unaccounted && unaccounted.is_empty() {
            unaccounted.push(UnaccountedPublicAddress::unknown_count());
        }
        self.unaccounted_public_addresses = unaccounted;
    }

    /// Records that the sink accepted the current in-memory snapshot.
    fn accept_durable(&mut self) { self.durable = self.snapshot(); }
}

/// Reads the real ledger's in-memory state as a snapshot.
fn in_memory_snapshot(ledger: &ResourceLedger) -> LedgerSnapshot {
    LedgerSnapshot {
        allocation: ledger.tag(),
        scope: ledger.scope(),
        entries: ledger.entries(),
        outcome_unknown: ledger.has_unknown_outcome(),
        pending_create: ledger.pending_create(),
        format_pending: ledger.has_format_pending(),
        format_pending_volume: ledger.format_pending_volume(),
        reported_root_id: ledger.reported_root_id(),
        attachment_uncertain: ledger.attachment_uncertain(),
        root_unproven: ledger.has_unproven_root(),
        public_addresses_unaccounted: ledger.has_unaccounted_public_addresses(),
        unaccounted_public_addresses: ledger.unaccounted_public_addresses(),
    }
}

/// Extracts a two-bit selector as a resource index.
fn low_two_bits(bits: u32) -> u8 { u8::try_from(bits & 0b11).expect("two bits fit in u8") }

/// Reads an optional resource identifier from a flag bit and a selector.
fn optional_id(seed: u32, flag_bit: u32, shift: u32) -> Option<String> {
    (seed & (1u32 << flag_bit) != 0).then(|| id(low_two_bits(seed >> shift)))
}

/// Builds a restored snapshot from generated seed bits.
fn snapshot_from_seed(
    seed: u32,
    allocation: &AllocationTag,
    scope: &AllocationScope,
) -> LedgerSnapshot {
    let mask = u8::try_from(seed & 0b1111).expect("four bits fit in u8");
    let mut unaccounted_public_addresses = Vec::new();
    if seed & (1u32 << 19) != 0 {
        unaccounted_public_addresses.push(UnaccountedPublicAddress::identified(format!(
            "ip-{}",
            low_two_bits(seed >> 21)
        )));
    }
    if seed & (1u32 << 20) != 0 {
        unaccounted_public_addresses.push(UnaccountedPublicAddress::unidentified());
    }
    LedgerSnapshot {
        allocation: allocation.clone(),
        scope: scope.clone(),
        entries: entries_from_mask(mask, Disposition::Owned),
        outcome_unknown: seed & (1u32 << 4) != 0,
        pending_create: match (seed >> 5) & 0b11 {
            1 => Some(PendingCreate::Server),
            2 => Some(PendingCreate::Volume),
            _ => None,
        },
        format_pending: seed & (1u32 << 7) != 0,
        format_pending_volume: optional_id(seed, 8, 9),
        reported_root_id: optional_id(seed, 11, 12),
        attachment_uncertain: optional_id(seed, 14, 15),
        root_unproven: seed & (1u32 << 17) != 0,
        public_addresses_unaccounted: seed & (1u32 << 18) != 0
            || seed & (1u32 << 19 | 1u32 << 20) != 0,
        unaccounted_public_addresses,
    }
}

/// Checks the real ledger and sink against the model after one step.
fn check_model(
    ledger: &ResourceLedger,
    sink: &RecordingSink,
    model: &Model,
) -> Result<(), TestCaseError> {
    prop_assert_eq!(
        in_memory_snapshot(ledger),
        model.snapshot(),
        "the in-memory snapshot must match the model"
    );
    let snapshots = sink.snapshots.lock().expect("snapshots");
    let last = snapshots.last().unwrap_or(&model.initial);
    prop_assert_eq!(
        last,
        &model.durable,
        "the last accepted snapshot must match the durable model"
    );
    drop(snapshots);
    for index in 0..RESOURCE_COUNT {
        let volume_id = id(index);
        let expected = model
            .durable
            .entries
            .iter()
            .find(|entry| entry.resource.id() == volume_id)
            .cloned();
        prop_assert_eq!(
            ledger.durable_volume(&volume_id),
            expected,
            "the durable view of {} must match the last accepted snapshot",
            volume_id
        );
    }
    prop_assert_eq!(
        ledger.durable_reported_root_id(),
        model.durable.reported_root_id.clone(),
        "the durable root identifier must match the last accepted snapshot"
    );
    let warnings = ledger.warnings();
    prop_assert_eq!(
        warnings.len(),
        model.warnings,
        "the warned mutation count must match the model"
    );
    for warning in warnings {
        prop_assert_eq!(
            warning.as_str(),
            "disk full",
            "every warning must carry the sink failure"
        );
    }
    prop_assert_eq!(
        *sink.clears.lock().expect("clears"),
        model.clears,
        "the sink clear count must match the model"
    );
    Ok(())
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(64))]

    /// Arbitrary operation sequences keep the ledger and durable view aligned
    /// with the model after every step.
    #[test]
    fn ledger_transitions_match_the_model(operations in prop::collection::vec(ledger_op(), 0..24)) {
        let sink = Arc::new(RecordingSink::default());
        let ledger = ResourceLedger::with_sink(scope(), sink.clone());
        let mut model = Model::new(&ledger);

        for op in operations {
            apply_operation(&ledger, sink.as_ref(), &mut model, op)?;
            check_model(&ledger, sink.as_ref(), &model)?;
        }
    }
}
