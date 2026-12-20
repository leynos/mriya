//! Classifying unrecorded resources plans records without writing them.
//!
//! The classification read may ask the provider which storage API owns an
//! attachment, but only the explicit record command persists the plan.

use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};

use rstest::rstest;

use super::{backend_fixture, cleanup_records::server_with_two_volumes};
use crate::{
    ownership::{
        AllocationScope,
        Disposition,
        LedgerPersistError,
        LedgerSink,
        LedgerSnapshot,
        ResourceKind,
        ResourceLedger,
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
