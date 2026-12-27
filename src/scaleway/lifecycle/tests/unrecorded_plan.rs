//! Classifying unrecorded resources plans records without writing them.
//!
//! The classification read may ask the provider which storage API owns an
//! attachment, but only the explicit record command persists the plan.

use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};

use rstest::rstest;

use super::{
    ToggleSink,
    backend_fixture,
    cleanup_records::{server, server_with_two_volumes},
};
use crate::{
    ownership::{
        AllocationScope,
        Disposition,
        LedgerPersistError,
        LedgerSink,
        LedgerSnapshot,
        ResourceKind,
        ResourceLedger,
        ResourceRef,
    },
    scaleway::{
        ScalewayBackend,
        lifecycle::records::{classify_unrecorded, record_unrecorded},
    },
};

/// A journal sink that counts writes without changing ledger behaviour.
#[derive(Debug, Default)]
struct WriteCounter(AtomicUsize);

impl WriteCounter {
    /// Returns how many durable writes the sink observed.
    fn count(&self) -> usize { self.0.load(Ordering::Relaxed) }
}

impl LedgerSink for WriteCounter {
    fn persist(&self, _snapshot: &LedgerSnapshot) -> Result<(), LedgerPersistError> {
        self.0.fetch_add(1, Ordering::Relaxed);
        Ok(())
    }
}

#[rstest]
#[tokio::test]
async fn classifying_unrecorded_resources_plans_without_writing_the_ledger(
    backend_fixture: ScalewayBackend,
) {
    let counter = Arc::new(WriteCounter::default());
    let ledger = ResourceLedger::with_sink(
        AllocationScope::new("zone", "proj"),
        Arc::clone(&counter) as Arc<dyn LedgerSink>,
    );

    let records = classify_unrecorded(&backend_fixture, &server_with_two_volumes(), &ledger)
        .await
        .expect("classification reads the provider without writing");

    assert!(
        records
            .entries()
            .iter()
            .any(|(resource, disposition)| resource.id() == "root"
                && *disposition == Disposition::Borrowed),
        "the plan must name the unrecorded root: {:?}",
        records.entries()
    );
    assert_eq!(counter.count(), 0, "classification must not persist");
    assert!(
        ledger.find(ResourceKind::InstanceVolume, "root").is_none(),
        "classification must not mutate the ledger"
    );
}

#[rstest]
#[tokio::test]
async fn recording_a_classified_plan_persists_every_entry(backend_fixture: ScalewayBackend) {
    let counter = Arc::new(WriteCounter::default());
    let ledger = ResourceLedger::with_sink(
        AllocationScope::new("zone", "proj"),
        Arc::clone(&counter) as Arc<dyn LedgerSink>,
    );
    let records = classify_unrecorded(&backend_fixture, &server_with_two_volumes(), &ledger)
        .await
        .expect("classification plans both volumes");
    let planned = records.entries().len();

    record_unrecorded(&ledger, records).expect("the record command persists the plan");

    assert_eq!(counter.count(), planned, "every planned entry is durable");
    assert_eq!(
        ledger
            .find(ResourceKind::InstanceVolume, "root")
            .map(|entry| entry.disposition),
        Some(Disposition::Borrowed)
    );
}

#[rstest]
#[tokio::test]
async fn a_memory_only_volume_keeps_its_disposition_and_persists_on_retry(
    backend_fixture: ScalewayBackend,
) {
    let sink = Arc::new(ToggleSink::new());
    let ledger = ResourceLedger::with_sink(
        AllocationScope::new("zone", "proj"),
        Arc::clone(&sink) as Arc<dyn LedgerSink>,
    );
    sink.set_failing(true);
    assert!(
        ledger
            .record_durable(
                ResourceRef::instance_volume("root", "zone"),
                Disposition::Retained,
            )
            .is_err(),
        "the failing sink must leave the volume memory-only"
    );
    assert!(ledger.durable_volume("root").is_none());

    let records = classify_unrecorded(&backend_fixture, &server_with_two_volumes(), &ledger)
        .await
        .expect("classification plans the memory-only volume");
    assert!(
        records
            .entries()
            .iter()
            .any(|(resource, disposition)| resource.id() == "root"
                && *disposition == Disposition::Retained),
        "a retry must preserve the retained disposition: {:?}",
        records.entries()
    );
    assert!(
        record_unrecorded(&ledger, records).is_err(),
        "the retry still cannot persist while the sink fails"
    );
    assert!(ledger.durable_volume("root").is_none());

    sink.set_failing(false);
    let replanned = classify_unrecorded(&backend_fixture, &server_with_two_volumes(), &ledger)
        .await
        .expect("classification plans the remaining memory-only record");
    record_unrecorded(&ledger, replanned).expect("the recovered sink persists the retry");
    assert_eq!(
        ledger.durable_volume("root").map(|entry| entry.disposition),
        Some(Disposition::Retained)
    );
}

#[rstest]
#[tokio::test]
async fn a_failed_new_volume_record_is_replanned_durably_on_retry(
    backend_fixture: ScalewayBackend,
) {
    let sink = Arc::new(ToggleSink::new());
    let ledger = ResourceLedger::with_sink(
        AllocationScope::new("zone", "proj"),
        Arc::clone(&sink) as Arc<dyn LedgerSink>,
    );
    sink.set_failing(true);
    let records = classify_unrecorded(&backend_fixture, &server_with_two_volumes(), &ledger)
        .await
        .expect("classification plans both unrecorded volumes");
    assert!(record_unrecorded(&ledger, records).is_err());
    assert!(ledger.durable_volume("root").is_none());

    sink.set_failing(false);
    let replanned = classify_unrecorded(&backend_fixture, &server_with_two_volumes(), &ledger)
        .await
        .expect("classification replans the memory-only record");
    record_unrecorded(&ledger, replanned)
        .expect("the recovered sink persists the replanned record");
    assert_eq!(
        ledger.durable_volume("root").map(|entry| entry.disposition),
        Some(Disposition::Borrowed)
    );
}

#[rstest]
#[tokio::test]
async fn a_memory_only_ip_is_replanned_and_persisted_on_retry(backend_fixture: ScalewayBackend) {
    let sink = Arc::new(ToggleSink::new());
    let ledger = ResourceLedger::with_sink(
        AllocationScope::new("zone", "proj"),
        Arc::clone(&sink) as Arc<dyn LedgerSink>,
    );
    sink.set_failing(true);
    assert!(
        ledger
            .record_durable(
                ResourceRef::public_ip("ip-1", "zone", true),
                Disposition::Owned,
            )
            .is_err(),
        "the failing sink must leave the address memory-only"
    );
    assert!(
        ledger
            .durable_entry(ResourceKind::PublicIp, "ip-1")
            .is_none()
    );
    let server = server(concat!(
        r#"{"id":"srv-1","zone":"zone","project":"proj","volumes":{},"#,
        r#""public_ips":[{"id":"ip-1","address":"10.0.0.1","dynamic":true}]}"#,
    ));

    let records = classify_unrecorded(&backend_fixture, &server, &ledger)
        .await
        .expect("classification plans the memory-only address");
    assert!(
        records
            .entries()
            .iter()
            .any(
                |(resource, disposition)| resource.kind() == ResourceKind::PublicIp
                    && resource.id() == "ip-1"
                    && *disposition == Disposition::Owned
            ),
        "a retry must plan the memory-only address: {:?}",
        records.entries()
    );
    assert!(record_unrecorded(&ledger, records).is_err());
    assert!(
        ledger
            .durable_entry(ResourceKind::PublicIp, "ip-1")
            .is_none()
    );

    sink.set_failing(false);
    let replanned = classify_unrecorded(&backend_fixture, &server, &ledger)
        .await
        .expect("classification replans the memory-only address");
    record_unrecorded(&ledger, replanned).expect("the recovered sink persists the address");
    assert_eq!(
        ledger
            .durable_entry(ResourceKind::PublicIp, "ip-1")
            .map(|entry| entry.disposition),
        Some(Disposition::Owned)
    );
}
