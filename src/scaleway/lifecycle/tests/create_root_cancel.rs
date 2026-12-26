//! Cancellation and failure while resolving a create response's root family.
//!
//! The create-reported root identifier must be durable before the family
//! lookup awaits the provider. These cases cancel the lookup or make it fail
//! after the create response arrived, then replay the durable snapshot through
//! cleanup and assert the original root evidence survives and the allocation
//! does not settle while its removal remains unverified.

use std::{
    sync::{Arc, Mutex, PoisonError},
    time::Duration,
};

use anyhow::{Context, Result};
use rstest::rstest;
use tokio::sync::oneshot;

use super::{
    backend_fixture,
    cleanup_flow::cleanup_with,
    create_flow::{
        REQUEST_ZONE,
        catalogue_reply,
        empty_image_page,
        image_page,
        request,
        run_create_with_ledger,
    },
    http_stub::{Reply, RequestObserver, StubApi},
};
use crate::{
    backend::Backend,
    bench::lifecycle::RecordingSink,
    ownership::{
        AllocationScope,
        JournalRef,
        LedgerPersistError,
        LedgerSink,
        LedgerSnapshot,
        PendingCreate,
        ResourceKind,
        ResourceLedger,
    },
    scaleway::{ScalewayBackend, ScalewayBackendError},
};

/// A journal sink that retains the latest snapshot for inspection.
#[derive(Debug, Default)]
pub(super) struct SnapshotSink {
    /// Most recent snapshot written, replaced on every persist.
    latest: Mutex<Option<LedgerSnapshot>>,
}

impl SnapshotSink {
    /// Returns the latest durable snapshot, when one was written.
    pub(super) fn latest(&self) -> Option<LedgerSnapshot> {
        self.latest
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }
}

impl LedgerSink for SnapshotSink {
    fn persist(&self, snapshot: &LedgerSnapshot) -> Result<(), LedgerPersistError> {
        *self.latest.lock().unwrap_or_else(PoisonError::into_inner) = Some(snapshot.clone());
        Ok(())
    }

    fn location(&self) -> Option<JournalRef> { None }
}

/// A create response whose root entry reports no `volume_type`, so its family
/// must be resolved through the provider's presence reads.
fn untyped_root_create_response() -> Reply {
    Reply::new(
        201,
        serde_json::json!({
            "server": {
                "id": "srv-untyped",
                "zone": REQUEST_ZONE,
                "project": "proj",
                "state": "stopped",
                "public_ip": {
                    "id": "ip-root",
                    "address": "192.0.2.10",
                    "dynamic": true
                },
                "volumes": {
                    "0": {"id": "vol-root-untyped", "boot": true}
                }
            }
        })
        .to_string(),
    )
}

/// A stopped server matching the untyped create fixture.
fn stopped_untyped_server() -> Reply {
    Reply::new(
        200,
        serde_json::json!({
            "server": {
                "id": "srv-untyped",
                "zone": REQUEST_ZONE,
                "project": "proj",
                "state": "stopped",
                "tags": [],
                "allowed_actions": [],
                "volumes": {}
            }
        })
        .to_string(),
    )
}

/// Observes the root volume presence read and signals once it arrived.
fn signal_on_root_read() -> (RequestObserver, oneshot::Receiver<()>) {
    let (ready_tx, receiver) = oneshot::channel();
    let slot = Arc::new(Mutex::new(Some(ready_tx)));
    let observer: RequestObserver = Arc::new(move |request| {
        if request.contains("/volumes/vol-root-untyped")
            && let Some(wake) = slot.lock().unwrap_or_else(PoisonError::into_inner).take()
        {
            let _sent = wake.send(());
        }
    });
    (observer, receiver)
}

/// Asserts the durable snapshot holds the server, address, and root evidence
/// but no resolved volume family.
fn assert_snapshot_retains_root_evidence(snapshot: &LedgerSnapshot) {
    assert_eq!(
        snapshot.reported_root_id.as_deref(),
        Some("vol-root-untyped")
    );
    assert!(
        snapshot
            .entries
            .iter()
            .any(|entry| { entry.resource.matches(ResourceKind::Server, "srv-untyped") })
    );
    assert!(
        snapshot
            .entries
            .iter()
            .any(|entry| { entry.resource.matches(ResourceKind::PublicIp, "ip-root") })
    );
    assert!(
        snapshot.entries.iter().all(|entry| !matches!(
            entry.resource.kind(),
            ResourceKind::InstanceVolume | ResourceKind::BlockVolume
        )),
        "the first phase must not guess a root family"
    );
    assert_eq!(snapshot.pending_create, Some(PendingCreate::Server));
}

/// Scenario: the create future is cancelled while the root family lookup
/// awaits the provider.
///
/// Invariant: the durable journal already names the server, its address, and
/// the original reported root identifier, with no guessed family. Replaying
/// that journal into cleanup keeps the original evidence, and a failed root
/// presence read leaves the outcome unknown without deleting the server.
#[rstest]
#[tokio::test]
async fn cancelling_family_resolution_keeps_the_reported_root_evidence(
    backend_fixture: ScalewayBackend,
) -> Result<()> {
    let sink = Arc::new(SnapshotSink::default());
    let ledger = ResourceLedger::with_sink(
        AllocationScope::new(REQUEST_ZONE, "proj"),
        Arc::clone(&sink) as Arc<dyn LedgerSink>,
    );
    let cleanup_backend = backend_fixture.clone();
    let (observer, root_read) = signal_on_root_read();
    let replies = vec![
        catalogue_reply(),
        image_page(),
        empty_image_page(),
        untyped_root_create_response(),
        Reply::new(200, String::from("{}")).delayed(Duration::from_secs(30)),
    ];
    let stub = StubApi::start_observed(replies, Some(observer)).await?;
    let mut backend = backend_fixture;
    backend.instance_api_base.clone_from(&stub.base_url);
    backend.block_api_base.clone_from(&stub.block_base_url);
    let create_request = request();
    let mut create = Box::pin(backend.create(&create_request, &ledger));
    tokio::select! {
        ready = root_read => {
            ready.context("the family-read observer ended without a request")?;
        }
        result = &mut create => {
            panic!("create finished before the family lookup could be cancelled: {result:?}")
        }
    }
    drop(create);

    let snapshot = sink.latest().context("the journal recorded a snapshot")?;
    assert_snapshot_retains_root_evidence(&snapshot);

    let replayed = ResourceLedger::in_memory(snapshot.scope.clone());
    replayed.restore_snapshot(snapshot)?;
    assert_eq!(
        replayed.reported_root_id().as_deref(),
        Some("vol-root-untyped"),
        "journal replay must retain the original root evidence"
    );

    let cleanup_replies = vec![
        Reply::new(403, String::from(r#"{"message":"denied"}"#)),
        stopped_untyped_server(),
        Reply::new(404, String::from("gone")),
        Reply::new(200, String::from(r#"{"ips":[]}"#)),
    ];
    let (result, requests) = cleanup_with(cleanup_backend, &replayed, cleanup_replies).await?;
    let failure = result.expect_err("an unresolved reported root cannot settle");

    assert!(
        failure.causes.iter().any(|cause| {
            cause.contains("reported root volume vol-root-untyped")
                && cause.contains("could not be resolved")
        }),
        "{failure:?}"
    );
    assert!(replayed.has_unknown_outcome());
    assert_eq!(
        replayed.reported_root_id().as_deref(),
        Some("vol-root-untyped")
    );
    assert!(
        !requests.iter().any(|sent| sent.starts_with("DELETE ")),
        "the server must not be deleted while its root is unverified: {requests:?}"
    );
    assert_eq!(
        requests.len(),
        4,
        "root read, blocked-server presence, and IP checks run"
    );
    Ok(())
}

/// Scenario: the root family lookup fails after the create response arrives.
///
/// Invariant: the server and reported root identifier remain recorded, the
/// outcome stays unknown with the pending marker kept, and no rollback delete
/// settles the unresolved allocation.
#[rstest]
#[tokio::test]
async fn a_failed_family_lookup_keeps_the_reported_root_unresolved(
    backend_fixture: ScalewayBackend,
) -> Result<()> {
    let ledger = super::create_flow::request_ledger();
    let replies = vec![
        catalogue_reply(),
        image_page(),
        empty_image_page(),
        untyped_root_create_response(),
        Reply::new(403, String::from(r#"{"message":"denied"}"#)),
    ];
    let sink = Arc::new(RecordingSink::default());

    let (result, requests, _events) =
        run_create_with_ledger(backend_fixture, ledger.clone(), replies, sink).await?;
    let error = result.expect_err("a failed family lookup cannot succeed");

    assert!(
        matches!(
            error,
            ScalewayBackendError::AllocationOutcomeUnknown { ref detail, .. }
                if detail.contains("vol-root-untyped")
        ),
        "{error:?}"
    );
    assert_eq!(
        ledger.reported_root_id().as_deref(),
        Some("vol-root-untyped")
    );
    assert!(ledger.find(ResourceKind::Server, "srv-untyped").is_some());
    assert_eq!(ledger.pending_create(), Some(PendingCreate::Server));
    assert!(ledger.has_unknown_outcome());
    assert!(
        ledger
            .find(ResourceKind::InstanceVolume, "vol-root-untyped")
            .is_none()
            && ledger
                .find(ResourceKind::BlockVolume, "vol-root-untyped")
                .is_none(),
        "a failed lookup must not guess a volume family"
    );
    assert_eq!(
        requests.len(),
        5,
        "the failed root read is the last request"
    );
    assert!(
        !requests.iter().any(|sent| sent.starts_with("DELETE ")),
        "no rollback may settle an unresolved root: {requests:?}"
    );
    Ok(())
}
