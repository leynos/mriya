//! Unit tests for recording, promotion, and persistence warnings.

use std::sync::{Arc, Mutex};

use camino::Utf8PathBuf;
use rstest::{fixture, rstest};

use super::{
    ALLOCATION_TAG_PREFIX,
    AllocationScope,
    AllocationTag,
    Disposition,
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

#[derive(Debug, Default)]
struct RecordingSink {
    snapshots: Mutex<Vec<LedgerSnapshot>>,
    fail: Mutex<bool>,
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

    fn location(&self) -> Option<Utf8PathBuf> { Some(Utf8PathBuf::from("/tmp/journal.json")) }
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
    ledger.record(ResourceRef::server("srv-1", "fr-par-1"), Disposition::Owned);
    ledger.record(
        ResourceRef::server("srv-1", "fr-par-1"),
        Disposition::Retained,
    );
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
    ledger.record(
        ResourceRef::public_ip("ip-1", "fr-par-1", true),
        Disposition::Owned,
    );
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
    ledger.record(
        ResourceRef::instance_volume("vol-1", "fr-par-1"),
        Disposition::Owned,
    );
    assert_eq!(ledger.entries().len(), 1);
    assert_eq!(ledger.warnings(), vec![String::from("disk full")]);
}

#[rstest]
fn record_all_durable_persists_one_snapshot(scope: AllocationScope) {
    let sink = Arc::new(RecordingSink::default());
    let ledger = ResourceLedger::with_sink(scope, sink.clone());

    ledger
        .record_all_durable(vec![
            (ResourceRef::server("srv-1", "fr-par-1"), Disposition::Owned),
            (
                ResourceRef::public_ip("ip-1", "fr-par-1", true),
                Disposition::Owned,
            ),
        ])
        .expect("the in-memory journal accepts the batch");

    let snapshots = sink.snapshots.lock().expect("snapshots");
    assert_eq!(snapshots.len(), 1, "the batch must persist exactly once");
    let entries = &snapshots.first().expect("the snapshot must exist").entries;
    assert_eq!(entries.len(), 2, "one snapshot must carry the whole batch");
}

#[rstest]
fn a_failed_record_all_durable_keeps_every_entry(scope: AllocationScope) {
    let sink = Arc::new(RecordingSink::default());
    let ledger = ResourceLedger::with_sink(scope, sink.clone());
    *sink.fail.lock().expect("fail flag") = true;

    let error = ledger
        .record_all_durable(vec![
            (ResourceRef::server("srv-1", "fr-par-1"), Disposition::Owned),
            (
                ResourceRef::instance_volume("vol-1", "fr-par-1"),
                Disposition::Owned,
            ),
        ])
        .expect_err("a failing sink must report the persistence failure");

    assert_eq!(
        error,
        LedgerError::Persist {
            message: String::from("disk full"),
        }
    );
    assert_eq!(
        ledger.entries().len(),
        2,
        "every entry must stay in memory for this process to clean up"
    );
}

#[rstest]
fn entries_with_filters_by_disposition(scope: AllocationScope) {
    let ledger = ResourceLedger::in_memory(scope);
    ledger.record(ResourceRef::server("srv-1", "fr-par-1"), Disposition::Owned);
    ledger.record(
        ResourceRef::instance_volume("vol-cache", "fr-par-1"),
        Disposition::Retained,
    );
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
    ledger.record(
        ResourceRef::instance_volume("vol-1", "fr-par-1"),
        Disposition::Owned,
    );
    ledger
        .promote(ResourceKind::InstanceVolume, "vol-1", Disposition::Retained)
        .expect("a recorded volume can be promoted");
    let entry = ledger
        .find(ResourceKind::InstanceVolume, "vol-1")
        .expect("the volume stays recorded");
    assert!(!entry.is_deletable());
}

#[test]
fn resource_kinds_name_themselves_and_report_billability() {
    let kinds = [
        ResourceKind::Server,
        ResourceKind::InstanceVolume,
        ResourceKind::BlockVolume,
        ResourceKind::PublicIp,
        ResourceKind::Image,
        ResourceKind::SshKey,
    ];
    let names = kinds.map(ResourceKind::as_str);
    assert_eq!(
        names,
        [
            "server",
            "instance-volume",
            "block-volume",
            "public-ip",
            "image",
            "ssh-key"
        ]
    );
    for kind in kinds {
        assert_eq!(kind.to_string(), kind.as_str());
    }
    assert!(ResourceKind::Server.is_billable());
    assert!(ResourceKind::InstanceVolume.is_billable());
    assert!(ResourceKind::BlockVolume.is_billable());
    assert!(ResourceKind::PublicIp.is_billable());
    assert!(!ResourceKind::Image.is_billable());
    assert!(!ResourceKind::SshKey.is_billable());
}

#[test]
fn dispositions_name_themselves_and_only_owned_is_deletable() {
    assert_eq!(Disposition::Owned.as_str(), "owned");
    assert_eq!(Disposition::Retained.as_str(), "retained");
    assert_eq!(Disposition::Borrowed.as_str(), "borrowed");
    assert_eq!(Disposition::Retained.to_string(), "retained");
    assert_eq!(Disposition::Borrowed.to_string(), "borrowed");
    assert!(Disposition::Owned.is_deletable());
    assert!(!Disposition::Retained.is_deletable());
    assert!(!Disposition::Borrowed.is_deletable());

    let entry = LedgerEntry::new(ResourceRef::server("srv-1", "zone"), Disposition::Borrowed);
    assert!(!entry.is_deletable());
}

#[test]
fn allocation_tags_accept_one_filename_component_only() {
    let tag = AllocationTag::parse("  mriya-alloc-abc123  ").expect("a valid tag parses");
    assert_eq!(tag.as_str(), "mriya-alloc-abc123");
    assert_eq!(tag.suffix(), "abc123");
    assert_eq!(tag.to_string(), "mriya-alloc-abc123");
    assert_eq!(
        String::from(tag.clone()),
        String::from("mriya-alloc-abc123")
    );
    assert_eq!(
        AllocationTag::try_from(String::from("mriya-alloc-abc123")).expect("a valid tag converts"),
        tag
    );

    for rejected in [
        "other-abc",
        ALLOCATION_TAG_PREFIX,
        "mriya-alloc-a/b",
        "mriya-alloc-a\\b",
        "mriya-alloc-..",
    ] {
        assert!(
            AllocationTag::parse(rejected).is_none(),
            "{rejected} must be rejected"
        );
    }
    let error = AllocationTag::try_from(String::from("nope"))
        .expect_err("an unprefixed tag cannot convert");
    assert!(error.contains("invalid allocation tag"), "{error}");
}

#[test]
fn resource_references_expose_their_constructed_metadata() {
    let server = ResourceRef::server("srv-1", "zone");
    assert_eq!(server.kind(), ResourceKind::Server);
    assert_eq!(server.id(), "srv-1");
    assert_eq!(server.zone(), "zone");
    assert_eq!(server.storage_family(), None);
    assert_eq!(server.ip_dynamic(), None);
    assert!(server.matches(ResourceKind::Server, "srv-1"));
    assert!(!server.matches(ResourceKind::Server, "srv-2"));
    assert_eq!(server.to_string(), "server srv-1@zone");

    assert_eq!(
        ResourceRef::instance_volume("vol-1", "zone").storage_family(),
        Some(StorageFamily::Instance)
    );
    assert_eq!(
        ResourceRef::block_volume("vol-1", "zone").storage_family(),
        Some(StorageFamily::Block)
    );
    assert_eq!(
        ResourceRef::public_ip("ip-1", "zone", true).ip_dynamic(),
        Some(true)
    );
    assert_eq!(
        ResourceRef::image("img-1", "zone").kind(),
        ResourceKind::Image
    );
    assert_eq!(
        ResourceRef::ssh_key("key-1", "zone").kind(),
        ResourceKind::SshKey
    );
}

#[rstest]
fn replace_entries_replaces_the_recorded_set(scope: AllocationScope) {
    let ledger = ResourceLedger::in_memory(scope);
    ledger.record(ResourceRef::server("srv-1", "zone"), Disposition::Owned);
    ledger.replace_entries(vec![LedgerEntry::new(
        ResourceRef::server("srv-2", "zone"),
        Disposition::Borrowed,
    )]);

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
    };

    ledger.restore_snapshot(snapshot);

    assert!(ledger.has_unknown_outcome());
    assert_eq!(ledger.entries().len(), 1);
    assert_eq!(ledger.pending_create(), Some(super::PendingCreate::Volume));
    assert!(ledger.has_format_pending());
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
    ledger.record(ResourceRef::server("srv-1", "zone"), Disposition::Owned);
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
fn clearing_the_journal_is_skipped_while_the_outcome_is_unknown(scope: AllocationScope) {
    let ledger = ResourceLedger::in_memory(scope);
    ledger.mark_outcome_unknown();

    ledger
        .clear_journal()
        .expect("no journal exists to remove, and the unknown outcome keeps it");
    assert!(ledger.has_unknown_outcome());

    ledger.resolve_outcome().expect("the in-memory flag clears");
    assert!(!ledger.has_unknown_outcome());
}

#[rstest]
fn journal_operations_report_the_sink_path(scope: AllocationScope) {
    let sink = Arc::new(RecordingSink::default());
    let ledger = ResourceLedger::with_sink(scope, sink);
    assert_eq!(
        ledger.journal_path(),
        Some(Utf8PathBuf::from("/tmp/journal.json"))
    );
}
