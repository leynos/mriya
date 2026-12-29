//! Pre-request failures of the production create path.
//!
//! The catalogue and image reads happen before any journal write or provider
//! allocation. These cases prove a stopped run and journal-write failures are
//! reported before a server is requested.

use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};

use anyhow::Result;
use rstest::rstest;

use super::{
    FailingSink,
    backend_fixture,
    create_flow::{catalogue_reply, empty_image_page, image_page, request},
    http_stub::{RequestObserver, with_stub_observed},
};
use crate::{
    backend::Backend,
    ownership::{
        AllocationScope,
        JournalRef,
        LedgerPersistError,
        LedgerSink,
        LedgerSnapshot,
        ResourceLedger,
    },
    run_control::{RunControl, StopReason},
    scaleway::{ScalewayBackend, ScalewayBackendError},
};

/// Journal sink that accepts the first write and fails the second.
#[derive(Debug)]
struct FailSecondPersist {
    /// Number of write attempts so far.
    calls: AtomicUsize,
}

impl FailSecondPersist {
    fn new() -> Self {
        Self {
            calls: AtomicUsize::new(0),
        }
    }
}

impl LedgerSink for FailSecondPersist {
    fn persist(&self, _snapshot: &LedgerSnapshot) -> Result<(), LedgerPersistError> {
        if self.calls.fetch_add(1, Ordering::Relaxed) == 0 {
            Ok(())
        } else {
            Err(LedgerPersistError::new("disk full"))
        }
    }

    fn location(&self) -> Option<JournalRef> { JournalRef::parse("/state/mriya/runs/journal.json") }
}

/// A ledger with the request's scope and the supplied journal sink.
fn request_ledger_with_sink(sink: Arc<dyn LedgerSink>) -> ResourceLedger {
    ResourceLedger::with_sink(AllocationScope::new("fr-par-2", "proj"), sink)
}

/// An observer that ignores every request.
fn ignore_requests() -> RequestObserver { Arc::new(|_request| {}) }

/// An observer that records an interrupt when the first request arrives.
fn stop_on_first_request(control: &RunControl) -> RequestObserver {
    let control = control.clone();
    Arc::new(move |_request| {
        let _recorded = control.request_stop(StopReason::Interrupted);
    })
}

#[rstest]
#[tokio::test]
async fn a_failed_initial_journal_write_is_reported_before_create(
    backend_fixture: ScalewayBackend,
) -> Result<()> {
    let ledger = request_ledger_with_sink(Arc::new(FailingSink));
    let replies = vec![catalogue_reply(), image_page(), empty_image_page()];

    let (result, requests) = with_stub_observed(
        backend_fixture,
        replies,
        ignore_requests(),
        async |backend| backend.create(&request(), &ledger).await,
    )
    .await?;

    let error = result.expect_err("a failed initial journal write must stop the create");
    assert!(
        matches!(error, ScalewayBackendError::Journal { .. }),
        "{error:?}"
    );
    assert_eq!(requests.len(), 3, "no create POST may follow the failure");
    assert!(ledger.pending_create().is_none());
    assert!(!ledger.has_unknown_outcome());
    Ok(())
}

#[rstest]
#[tokio::test]
async fn a_failed_pending_marker_write_is_reported_before_create(
    backend_fixture: ScalewayBackend,
) -> Result<()> {
    let ledger = request_ledger_with_sink(Arc::new(FailSecondPersist::new()));
    let replies = vec![catalogue_reply(), image_page(), empty_image_page()];

    let (result, requests) = with_stub_observed(
        backend_fixture,
        replies,
        ignore_requests(),
        async |backend| backend.create(&request(), &ledger).await,
    )
    .await?;

    let error = result.expect_err("a failed pending marker must stop the create");
    assert!(
        matches!(error, ScalewayBackendError::Journal { .. }),
        "{error:?}"
    );
    assert_eq!(requests.len(), 3, "no create POST may follow the failure");
    assert!(ledger.pending_create().is_none());
    assert!(!ledger.has_unknown_outcome());
    Ok(())
}

#[rstest]
#[tokio::test]
async fn a_stop_during_plan_resolution_is_reported_before_create(
    backend_fixture: ScalewayBackend,
) -> Result<()> {
    let control = RunControl::new();
    let observer = stop_on_first_request(&control);
    let ledger = ResourceLedger::in_memory(AllocationScope::new("fr-par-2", "proj"));
    let replies = vec![catalogue_reply(), image_page(), empty_image_page()];

    let (result, requests) = with_stub_observed(
        backend_fixture.with_run_control(control),
        replies,
        observer,
        async |backend| backend.create(&request(), &ledger).await,
    )
    .await?;

    let error = result.expect_err("a stopped run must not create a server");
    assert!(
        matches!(
            error,
            ScalewayBackendError::Stopped(StopReason::Interrupted)
        ),
        "{error:?}"
    );
    assert_eq!(
        requests.len(),
        3,
        "plan resolution completes, then the create is refused"
    );
    assert!(ledger.pending_create().is_none());
    Ok(())
}
