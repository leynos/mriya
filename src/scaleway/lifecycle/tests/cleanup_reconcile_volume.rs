//! Reconciliation of pending volume creates during cleanup.
//!
//! A pending-volume marker must be reconciled by tag even when another volume,
//! such as `init`'s cache, is already recorded. The existing entry does not
//! prove the pending allocation was recorded.

use anyhow::Result;
use rstest::rstest;

use super::{
    backend_fixture,
    cleanup_flow::{NO_VOLUMES, cleanup_with, ledger_with},
    http_stub::Reply,
};
use crate::{
    ownership::{Disposition, PendingCreate, ResourceKind, ResourceRef},
    scaleway::ScalewayBackend,
};

/// A volume object carrying `tag` and identifier `id`.
fn volume_object(tag: &str, id: &str) -> String {
    format!(r#"{{"id":"{id}","volume_type":"l_ssd","zone":"zone","tags":["{tag}"]}}"#)
}

/// A single-volume response naming `id`.
fn volume_response(id: &str) -> String {
    format!(r#"{{"volume":{{"id":"{id}","volume_type":"l_ssd","zone":"zone"}}}}"#)
}

/// Scenario: a recorded retained cache volume exists when cleanup starts with
/// a pending volume marker.
///
/// Invariant: cleanup still lists volumes by the allocation tag, records the
/// pending allocation durably without changing the cache's retained
/// disposition, and only then settles the marker, deletes the pending volume,
/// and preserves the cache.
#[rstest]
#[tokio::test]
async fn a_pending_volume_with_a_recorded_cache_is_still_reconciled(
    backend_fixture: ScalewayBackend,
) -> Result<()> {
    let ledger = ledger_with(&[(
        ResourceRef::instance_volume("vol-cache", "zone"),
        Disposition::Retained,
    )]);
    ledger
        .mark_pending_create(PendingCreate::Volume)
        .expect("the in-memory journal records the marker");
    let tag = ledger.tag();
    let replies = vec![
        Reply::new(
            200,
            format!(
                r#"{{"volumes":[{}]}}"#,
                volume_object(tag.as_str(), "vol-pending")
            ),
        ),
        Reply::new(200, NO_VOLUMES),
        Reply::new(200, NO_VOLUMES),
        Reply::new(200, volume_response("vol-pending")),
        Reply::new(204, ""),
        Reply::new(404, "gone"),
        Reply::new(200, NO_VOLUMES),
        Reply::new(200, NO_VOLUMES),
        Reply::new(200, volume_response("vol-cache")),
    ];

    let (result, requests) = cleanup_with(backend_fixture, &ledger, replies).await?;
    let report = result.expect("the pending volume is reconciled and the cache preserved");

    assert_eq!(
        ledger.pending_create(),
        None,
        "reconciliation settles the marker only after recording the pending volume"
    );
    assert_eq!(
        ledger
            .find(ResourceKind::InstanceVolume, "vol-cache")
            .map(|entry| entry.disposition),
        Some(Disposition::Retained),
        "reconciliation must not change the cache's retained disposition"
    );
    assert!(
        ledger
            .find(ResourceKind::InstanceVolume, "vol-pending")
            .is_some(),
        "the pending allocation must be recorded before deletion"
    );
    assert!(
        report
            .removed
            .contains(&ResourceRef::instance_volume("vol-pending", "zone")),
        "{report:?}"
    );
    assert!(
        report
            .preserved
            .contains(&ResourceRef::instance_volume("vol-cache", "zone")),
        "{report:?}"
    );
    assert!(
        requests
            .first()
            .is_some_and(|request| { request.starts_with("GET /instance/v1/zones/zone/volumes") }),
        "the pending volume must be reconciled by tag before deletion: {requests:?}"
    );
    Ok(())
}
