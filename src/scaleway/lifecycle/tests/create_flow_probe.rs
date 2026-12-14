//! Create-flow runs that observe the ledger at the provider request boundary.
//!
//! Asserting a record only after `create` returns would pass even if the
//! resource were recorded after the request that depends on it. These helpers
//! run the real `Backend::create` while a loopback stub reports each request as
//! it arrives, so a case can inspect the ledger exactly when a DELETE is sent.

use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

use anyhow::Result;

use super::{
    create_flow::request,
    http_stub::{Reply, RequestObserver, with_stub_observed},
};
use crate::{
    backend::Backend,
    bench::lifecycle::{LifecycleEvent, RecordingSink},
    ownership::{ResourceKind, ResourceLedger},
    scaleway::{ScalewayBackend, ScalewayBackendError},
};

/// The ledger, sink, and observer an observed create run shares.
///
/// Grouping them keeps the run's signature short and makes the observation
/// point explicit at each call site.
pub(super) struct ObservedCreate {
    /// Ledger the create records into.
    pub(super) ledger: ResourceLedger,
    /// Sink receiving the lifecycle events.
    pub(super) sink: Arc<RecordingSink>,
    /// Observer called when the stub receives each request.
    pub(super) observer: RequestObserver,
}

/// Runs `create` while its observer sees each request as the stub receives it.
pub(super) async fn run_create_with_ledger_observed(
    backend: ScalewayBackend,
    replies: Vec<Reply>,
    run: ObservedCreate,
) -> Result<(
    Result<crate::backend::InstanceHandle, ScalewayBackendError>,
    Vec<String>,
    Vec<LifecycleEvent>,
)> {
    let ObservedCreate {
        ledger,
        sink,
        observer,
    } = run;
    let observed = backend.with_lifecycle_sink(sink.clone());
    let (result, requests) = with_stub_observed(observed, replies, observer, async |stubbed| {
        stubbed.create(&request(), &ledger).await
    })
    .await?;
    Ok((result, requests, sink.events()))
}

/// Observes whether `server_id` is already recorded when the DELETE arrives.
pub(super) fn server_recorded_at_delete(
    ledger: &ResourceLedger,
    server_id: &str,
) -> (RequestObserver, Arc<AtomicBool>) {
    let recorded = Arc::new(AtomicBool::new(false));
    let flag = Arc::clone(&recorded);
    let probe_ledger = ledger.clone();
    let probe_id = server_id.to_owned();
    let observer: RequestObserver = Arc::new(move |request| {
        if request.starts_with("DELETE ") {
            let found = probe_ledger.find(ResourceKind::Server, &probe_id).is_some();
            flag.store(found, Ordering::SeqCst);
        }
    });
    (observer, recorded)
}
