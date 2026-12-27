//! Production-path regressions for a volume create whose response times out.
//!
//! A provider may accept a volume POST and withhold its response until the
//! per-request deadline. Such a timeout is not proof the provider rejected the
//! request, so the pending marker must survive, the allocation is reconciled by
//! tag, and cleanup or recovery must still find the volume or keep the
//! journal.

use std::{sync::Arc, time::Duration};

use anyhow::{Context, Result};
use camino::Utf8PathBuf;
use rstest::rstest;
use tempfile::TempDir;

use super::{
    backend_fixture,
    cleanup_flow::{NO_SERVERS, NO_VOLUMES, cleanup_unchecked},
    http_stub::{Reply, StubApi},
    one_listing_reconcile_window,
};
use crate::{
    ownership::{
        AllocationScope,
        AllocationTag,
        Disposition,
        PendingCreate,
        ResourceKind,
        ResourceLedger,
        ResourceRef,
    },
    recovery::{AmbientIdentity, JournalStore},
    scaleway::{ScalewayBackendError, lifecycle::HTTP_TIMEOUT},
    volume::{VolumeHandle, VolumeRequest},
};

/// A journal-backed ledger scoped to the volume request's zone and project.
struct JournalLedger {
    /// Temporary directory guard keeping the journal alive.
    _temp: TempDir,
    /// Store holding the journal.
    store: JournalStore,
    /// Path of the journal file.
    path: Utf8PathBuf,
    /// Ledger whose writes persist through the journal.
    ledger: ResourceLedger,
}

/// Builds a journal-backed ledger matching the request fixture's scope.
fn journal_ledger() -> Result<JournalLedger> {
    let temp = TempDir::new()?;
    let root = Utf8PathBuf::from_path_buf(temp.path().to_path_buf())
        .map_err(|path| anyhow::anyhow!("temporary path is not UTF-8: {path:?}"))?
        .join("mriya")
        .join("runs");
    let store = JournalStore::at_root(root);
    let tag = AllocationTag::generate();
    let journal = store.handle(&tag, &AmbientIdentity)?;
    let path = journal.path().to_path_buf();
    let ledger = ResourceLedger::with_tag(
        AllocationScope::new("zone", "proj"),
        tag,
        Some(Arc::new(journal)),
    );
    Ok(JournalLedger {
        _temp: temp,
        store,
        path,
        ledger,
    })
}

/// The cache-volume request shared by the timeout cases.
fn volume_request() -> VolumeRequest { VolumeRequest::new("cache", 10_000_000_000, "zone", "proj") }

/// A volume listing page naming `id` with allocation `tag`.
fn tagged_volume_page(tag: &str, id: &str) -> String {
    serde_json::json!({
        "volumes": [{
            "id": id,
            "zone": "zone",
            "volume_type": "b_ssd",
            "tags": [tag],
        }]
    })
    .to_string()
}

/// A single-volume read response naming `id`.
fn volume_response(id: &str) -> String {
    format!(r#"{{"volume":{{"id":"{id}","volume_type":"b_ssd","zone":"zone"}}}}"#)
}

/// Runs a create against a stub whose first reply withholds headers until the
/// paused clock passes `HTTP_TIMEOUT`.
async fn run_withheld_create(
    ledger: &ResourceLedger,
    replies: Vec<Reply>,
) -> Result<(Result<VolumeHandle, ScalewayBackendError>, Vec<String>)> {
    let mut backend = backend_fixture();
    let stub = StubApi::start(replies).await?;
    backend.instance_api_base.clone_from(&stub.base_url);
    backend.block_api_base.clone_from(&stub.block_base_url);

    let call_backend = backend.clone();
    let call_ledger = ledger.clone();
    let mut call = tokio::spawn(async move {
        call_backend
            .create_volume(&volume_request(), &call_ledger)
            .await
    });
    stub.wait_for_requests(1).await?;

    // Pause only after the POST arrived, so loopback work cannot let the clock
    // auto-advance before the production deadline is armed.
    tokio::time::pause();
    tokio::time::advance(HTTP_TIMEOUT + Duration::from_secs(1)).await;
    let completed = tokio::time::timeout(Duration::from_secs(2), &mut call)
        .await
        .context("the timed-out create should finish at its request deadline")?;
    let result = completed.context("the create task should not panic")?;
    let requests = stub.finish().await?;
    tokio::time::resume();
    Ok((result, requests))
}

/// Scenario: the provider accepts the POST but withholds the response until
/// the request timeout, and the tag listing is denied.
///
/// Invariant: the timeout is an ambiguous allocation, not a refusal: the
/// pending marker and unknown-outcome flag survive, the journal is retained,
/// and the listing was attempted by allocation tag.
#[rstest]
#[tokio::test]
async fn a_withheld_create_timeout_keeps_the_pending_marker_and_journal() -> Result<()> {
    let fixture = journal_ledger()?;
    let ledger = fixture.ledger.clone();
    let replies = vec![
        Reply::withheld(),
        Reply::new(403, r#"{"message":"denied","type":"denied"}"#),
    ];

    let (result, requests) = run_withheld_create(&ledger, replies).await?;

    let error = result.expect_err("a timed-out create cannot be reported settled");
    assert!(
        matches!(
            error,
            ScalewayBackendError::AllocationOutcomeUnknown { ref detail, .. }
                if detail.contains("timed out") && detail.contains("reconciliation failed")
        ),
        "{error:?}"
    );
    assert_eq!(
        requests.len(),
        2,
        "the tag listing follows the timed-out POST"
    );
    assert!(
        requests
            .first()
            .is_some_and(|request| request.starts_with("POST /instance/v1/zones/zone/volumes")),
        "{requests:?}"
    );
    assert!(
        requests.get(1).is_some_and(|request| request
            .starts_with("GET /instance/v1/zones/zone/volumes?")
            && request.contains("tags=")),
        "the follow-up must list by allocation tag: {requests:?}"
    );
    assert_eq!(ledger.pending_create(), Some(PendingCreate::Volume));
    assert!(ledger.has_unknown_outcome());
    assert!(
        matches!(ledger.entries().as_slice(), []),
        "an unresolved create must not record entries"
    );

    let record = fixture.store.load(&fixture.path)?;
    assert_eq!(
        record.pending_create,
        Some(crate::recovery::JournalPendingCreate::Volume),
        "the retained journal must keep the pending marker"
    );
    assert!(record.outcome_unknown);
    assert!(fixture.path.exists(), "the journal must remain on disk");
    Ok(())
}

/// Scenario: the provider accepts the POST and withholds the response through
/// the request timeout, and the tag listing finds the created volume.
///
/// Invariant: reconciliation returns the created handle, records it durably as
/// owned, and settles the pending marker.
#[rstest]
#[tokio::test]
async fn a_withheld_create_timeout_reconciles_the_created_volume() -> Result<()> {
    let fixture = journal_ledger()?;
    let ledger = fixture.ledger.clone();
    let tag = ledger.tag();
    let replies = vec![
        Reply::withheld(),
        Reply::new(200, tagged_volume_page(tag.as_str(), "vol-recon")),
        Reply::new(200, NO_VOLUMES),
        Reply::new(200, NO_VOLUMES),
    ];

    let (result, requests) = run_withheld_create(&ledger, replies).await?;

    let handle = result.expect("the created volume must be found by tag");
    assert_eq!(handle.id, "vol-recon");
    assert_eq!(requests.len(), 4, "the POST and three listing pages run");
    assert_eq!(ledger.pending_create(), None);
    assert!(!ledger.has_unknown_outcome());
    assert_eq!(
        ledger
            .find(ResourceKind::InstanceVolume, "vol-recon")
            .map(|entry| entry.disposition),
        Some(Disposition::Owned)
    );
    let record = fixture.store.load(&fixture.path)?;
    assert_eq!(record.pending_create, None);
    assert!(!record.outcome_unknown);
    Ok(())
}

/// Scenario: a create timed out with an unknown outcome, and cleanup later
/// reconciles the volume by tag.
///
/// Invariant: cleanup records and deletes the timed-out volume, while the
/// unknown-outcome flag keeps the journal on disk for a later recovery pass.
#[rstest]
#[tokio::test]
async fn cleanup_finds_a_timed_out_volume_and_retains_the_journal() -> Result<()> {
    let fixture = journal_ledger()?;
    let ledger = fixture.ledger.clone();
    let tag = ledger.tag();
    let (result, _) = run_withheld_create(
        &ledger,
        vec![
            Reply::withheld(),
            Reply::new(403, r#"{"message":"denied","type":"denied"}"#),
        ],
    )
    .await?;
    assert!(
        matches!(
            result,
            Err(ScalewayBackendError::AllocationOutcomeUnknown { .. })
        ),
        "{result:?}"
    );

    let mut backend = backend_fixture();
    one_listing_reconcile_window(&mut backend);
    let replies = vec![
        // The unknown outcome also reconciles servers; one empty listing is
        // enough and the short window ends the poll.
        Reply::new(200, NO_SERVERS),
        Reply::new(200, tagged_volume_page(tag.as_str(), "vol-timeout")),
        Reply::new(200, NO_VOLUMES),
        Reply::new(200, NO_VOLUMES),
        Reply::new(200, volume_response("vol-timeout")),
        Reply::new(204, ""),
        Reply::new(404, "gone"),
        Reply::new(200, NO_VOLUMES),
        Reply::new(200, NO_VOLUMES),
    ];

    let cleanup_result = cleanup_unchecked(backend, &ledger, replies).await?;
    let report = cleanup_result.expect("the timed-out volume is reconciled and deleted");

    assert_eq!(
        report.removed,
        vec![ResourceRef::instance_volume("vol-timeout", "zone")]
    );
    assert_eq!(ledger.pending_create(), None);
    assert!(
        ledger.has_unknown_outcome(),
        "cleanup leaves the unknown flag for recovery's resolution pass"
    );
    assert!(fixture.path.exists(), "the journal must remain on disk");
    let record = fixture.store.load(&fixture.path)?;
    assert!(record.outcome_unknown);
    assert!(
        !record.entries.is_empty(),
        "the reconciled volume must be recorded before deletion"
    );
    Ok(())
}
