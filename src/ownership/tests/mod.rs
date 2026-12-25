//! Unit tests for recording, promotion, and persistence warnings.

use std::sync::{Arc, Mutex};

use rstest::{fixture, rstest};

use super::{
    ALLOCATION_TAG_PREFIX,
    AllocationScope,
    AllocationTag,
    Disposition,
    JournalRef,
    LedgerEntry,
    LedgerError,
    LedgerPersistError,
    LedgerSink,
    LedgerSnapshot,
    ResourceKind,
    ResourceLedger,
    ResourceRef,
    StorageFamily,
};

mod durable;
mod guard_overlap;
mod policy;
mod properties;
mod public_addresses;
mod public_addresses_multi;
mod record;
mod root_resolution;
mod transition_properties;
mod transitions;
mod types;

#[derive(Debug, Default)]
struct RecordingSink {
    snapshots: Mutex<Vec<LedgerSnapshot>>,
    fail: Mutex<bool>,
    clears: Mutex<u32>,
}

impl LedgerSink for RecordingSink {
    fn persist(&self, snapshot: &LedgerSnapshot) -> Result<(), LedgerPersistError> {
        if *self.fail.lock().expect("fail flag") {
            return Err(LedgerPersistError::new("disk full"));
        }
        self.snapshots
            .lock()
            .expect("snapshots")
            .push(snapshot.clone());
        Ok(())
    }

    fn location(&self) -> Option<JournalRef> { JournalRef::parse("/tmp/journal.json") }

    fn clear(&self) -> Result<(), LedgerPersistError> {
        *self.clears.lock().expect("clears") += 1;
        Ok(())
    }
}

#[fixture]
fn scope() -> AllocationScope {
    AllocationScope {
        zone: String::from("fr-par-1"),
        project_id: String::from("project"),
    }
}

#[rstest]
fn record_twice_keeps_one_entry(scope: AllocationScope) {
    let ledger = ResourceLedger::in_memory(scope);
    ledger
        .record(ResourceRef::server("srv-1", "fr-par-1"), Disposition::Owned)
        .expect("the in-memory ledger persists");
    ledger
        .record(
            ResourceRef::server("srv-1", "fr-par-1"),
            Disposition::Retained,
        )
        .expect("the in-memory ledger persists");
    let entries = ledger.entries();
    assert_eq!(entries.len(), 1);
    assert_eq!(
        entries.first().map(|entry| entry.disposition),
        Some(Disposition::Retained)
    );
}

#[rstest]
fn promote_requires_a_recorded_resource(scope: AllocationScope) {
    let ledger = ResourceLedger::in_memory(scope);
    let err = ledger
        .promote(ResourceKind::Server, "missing", Disposition::Retained)
        .expect_err("promotion of an unrecorded resource must fail");
    assert_eq!(
        err,
        LedgerError::NotRecorded {
            kind: ResourceKind::Server,
            id: String::from("missing"),
        }
    );
}

#[rstest]
fn record_persists_every_snapshot(scope: AllocationScope) {
    let sink = Arc::new(RecordingSink::default());
    let ledger = ResourceLedger::with_sink(scope, sink.clone());
    ledger
        .persist_initial()
        .expect("the initial snapshot must persist");
    ledger
        .record(
            ResourceRef::public_ip("ip-1", "fr-par-1", true),
            Disposition::Owned,
        )
        .expect("the recording sink accepts the snapshot");
    let snapshots = sink.snapshots.lock().expect("snapshots");
    assert_eq!(snapshots.len(), 2);
    let initial = snapshots.first().expect("the initial snapshot must exist");
    assert_eq!(initial.entries.len(), 0);
    let recorded = snapshots.get(1).expect("the recorded snapshot must exist");
    assert_eq!(recorded.entries.len(), 1);
    assert_eq!(
        recorded
            .entries
            .first()
            .and_then(|entry| entry.resource.ip_dynamic()),
        Some(true),
        "the dynamic IP flag must survive persistence"
    );
}

#[rstest]
fn a_failed_persist_keeps_the_in_memory_record(scope: AllocationScope) {
    let sink = Arc::new(RecordingSink::default());
    let ledger = ResourceLedger::with_sink(scope, sink.clone());
    *sink.fail.lock().expect("fail flag") = true;
    ledger.record_tolerant(
        ResourceRef::instance_volume("vol-1", "fr-par-1"),
        Disposition::Owned,
    );
    assert_eq!(ledger.entries().len(), 1);
    assert_eq!(ledger.warnings(), vec![String::from("disk full")]);
}

#[rstest]
fn entries_with_filters_by_disposition(scope: AllocationScope) {
    let ledger = ResourceLedger::in_memory(scope);
    ledger
        .record(ResourceRef::server("srv-1", "fr-par-1"), Disposition::Owned)
        .expect("the in-memory ledger persists");
    ledger
        .record(
            ResourceRef::instance_volume("vol-cache", "fr-par-1"),
            Disposition::Retained,
        )
        .expect("the in-memory ledger persists");
    assert_eq!(
        ledger
            .entries_with(Disposition::Retained)
            .first()
            .map(|entry| entry.resource.id()),
        Some("vol-cache")
    );
    assert_eq!(
        ledger
            .entries_with(Disposition::Owned)
            .first()
            .map(|entry| entry.resource.id()),
        Some("srv-1")
    );
    assert_eq!(
        ledger
            .entries_of(ResourceKind::Server)
            .first()
            .map(|entry| entry.resource.id()),
        Some("srv-1")
    );
}

#[rstest]
fn a_promoted_volume_is_no_longer_deletable(scope: AllocationScope) {
    let ledger = ResourceLedger::in_memory(scope);
    ledger
        .record(
            ResourceRef::instance_volume("vol-1", "fr-par-1"),
            Disposition::Owned,
        )
        .expect("the in-memory ledger persists");
    ledger
        .promote(ResourceKind::InstanceVolume, "vol-1", Disposition::Retained)
        .expect("a recorded volume can be promoted");
    let entry = ledger
        .find(ResourceKind::InstanceVolume, "vol-1")
        .expect("the volume stays recorded");
    assert!(!entry.is_deletable());
}

#[rstest]
fn replace_entries_replaces_the_recorded_set(scope: AllocationScope) {
    let ledger = ResourceLedger::in_memory(scope);
    ledger
        .record(ResourceRef::server("srv-1", "zone"), Disposition::Owned)
        .expect("the in-memory ledger persists");
    ledger
        .replace_entries(vec![LedgerEntry::new(
            ResourceRef::server("srv-2", "zone"),
            Disposition::Borrowed,
        )])
        .expect("the in-memory ledger persists");

    let entries = ledger.entries();
    assert_eq!(entries.len(), 1);
    assert_eq!(
        entries.first().map(|entry| entry.resource.id()),
        Some("srv-2")
    );
}

#[rstest]
fn restore_snapshot_restores_entries_and_flags(scope: AllocationScope) {
    let ledger = ResourceLedger::in_memory(scope);
    let snapshot = LedgerSnapshot {
        allocation: ledger.tag(),
        scope: ledger.scope(),
        entries: vec![LedgerEntry::new(
            ResourceRef::server("srv-1", "zone"),
            Disposition::Owned,
        )],
        outcome_unknown: true,
        pending_create: Some(super::PendingCreate::Volume),
        format_pending: true,
        format_pending_volume: Some(String::from("vol-1")),
        reported_root_id: Some(String::from("vol-1")),
        attachment_uncertain: None,
        root_unproven: false,
        public_addresses_unaccounted: true,
        unaccounted_public_addresses: vec![crate::ownership::UnaccountedPublicAddress::identified(
            "ip-orphan",
        )],
    };

    ledger
        .restore_snapshot(snapshot)
        .expect("the in-memory ledger persists");

    assert!(ledger.has_unknown_outcome());
    assert!(ledger.has_unaccounted_public_addresses());
    assert_eq!(ledger.entries().len(), 1);
    assert_eq!(ledger.pending_create(), Some(super::PendingCreate::Volume));
    assert!(ledger.has_format_pending());
    assert_eq!(
        ledger.format_pending_volume(),
        Some(String::from("vol-1")),
        "the marked volume must survive the restore"
    );
}

#[rstest]
fn a_failed_durable_record_is_reported_but_kept_in_memory(scope: AllocationScope) {
    let sink = Arc::new(RecordingSink::default());
    let ledger = ResourceLedger::with_sink(scope, sink.clone());
    *sink.fail.lock().expect("fail flag") = true;

    let error = ledger
        .record_durable(ResourceRef::server("srv-1", "zone"), Disposition::Owned)
        .expect_err("the journal write must fail");

    assert_eq!(
        error,
        LedgerError::Persist {
            message: String::from("disk full"),
        }
    );
    assert!(ledger.find(ResourceKind::Server, "srv-1").is_some());
}

#[rstest]
fn a_failed_promotion_persist_reports_the_error(scope: AllocationScope) {
    let sink = Arc::new(RecordingSink::default());
    let ledger = ResourceLedger::with_sink(scope, sink.clone());
    ledger
        .record(ResourceRef::server("srv-1", "zone"), Disposition::Owned)
        .expect("the recording sink accepts the snapshot");
    *sink.fail.lock().expect("fail flag") = true;

    let error = ledger
        .promote(ResourceKind::Server, "srv-1", Disposition::Retained)
        .expect_err("the journal write must fail");

    assert!(matches!(error, LedgerError::Persist { .. }), "{error:?}");
    assert_eq!(
        ledger
            .find(ResourceKind::Server, "srv-1")
            .map(|entry| entry.disposition),
        Some(Disposition::Retained)
    );
}

#[rstest]
fn journal_operations_report_the_sink_path(scope: AllocationScope) {
    let sink = Arc::new(RecordingSink::default());
    let ledger = ResourceLedger::with_sink(scope, sink);
    assert_eq!(
        ledger.journal_path(),
        JournalRef::parse("/tmp/journal.json")
    );
}
