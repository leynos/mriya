//! Ownership-aware cleanup after a create fails at attach or power-on.
//!
//! The create response in these cases reports a dynamic public address, which
//! the backend records as owned before it attempts to finish the server. When
//! attachment or power-on then fails, the failed-create rollback deletes only
//! the server; the owned address survives that delete and must be released by
//! cleanup. Both cases drive the production `Backend::create` and
//! `Backend::cleanup` entry points, and assert the provider's state, not just
//! the returned report.

use std::time::Duration;

use anyhow::Result;
use rstest::rstest;

use super::{
    backend_fixture,
    create_flow::{
        REQUEST_ZONE,
        block_volume_reply,
        catalogue_reply,
        created_response,
        empty_image_page,
        image_page,
        request,
        request_ledger,
    },
    fake_api::{FakeApi, FakeIp, FakeVolume},
    http_stub::{Reply, with_stub},
};
use crate::{
    backend::Backend,
    ownership::{Disposition, ResourceKind, ResourceRef},
    scaleway::{ScalewayBackend, ScalewayBackendError},
};

/// Starts a fake provider holding only the resources that outlived the
/// failed-create rollback and points `backend` at it.
///
/// The create path already recorded the server and root, so cleanup's unknown
/// outcome only triggers the tag-reconciliation poll, bounded by a short
/// window. The fake holds only what the rollback could not delete: the
/// surviving block volume reads as available, so the idle wait returns at once.
async fn fake_after_rollback(
    ip_ids: &[&str],
    block_volume_ids: &[&str],
) -> Result<(FakeApi, ScalewayBackend)> {
    let api = FakeApi::start().await?;
    {
        let mut state = api.lock();
        for id in ip_ids {
            state.ips.insert(
                (*id).to_owned(),
                FakeIp {
                    id: (*id).to_owned(),
                    address: String::from("192.0.2.10"),
                    dynamic: true,
                    tags: Vec::new(),
                    project: String::new(),
                    zone: String::new(),
                },
            );
        }
        for id in block_volume_ids {
            state.block_volumes.insert(
                (*id).to_owned(),
                FakeVolume {
                    id: (*id).to_owned(),
                    zone: String::from(REQUEST_ZONE),
                    volume_type: String::from("sbs_volume"),
                    size: 20_000_000_000,
                    attached_to: None,
                    tags: Vec::new(),
                    project: String::new(),
                },
            );
        }
    }
    let mut backend = backend_fixture();
    backend.instance_api_base = String::from(api.instance_base());
    backend.block_api_base = String::from(api.block_base());
    // A short window lets the idle read observe the surviving root as
    // available while bounding the tag-reconciliation poll.
    backend.wait_timeout = Duration::from_millis(10);
    backend.poll_interval = Duration::from_millis(50);
    Ok((api, backend))
}

/// Asserts cleanup deleted the surviving SBS root and verified its absence.
///
/// The fake returns 404 for the deleted volume and omits it from every
/// listing, so cleanup can only report the root removed after a successful
/// delete followed by an absence read.
fn assert_root_deleted_and_verified(api: &FakeApi, report: &crate::cleanup::CleanupReport) {
    let root = ResourceRef::block_volume("vol-sbs-root-recorded", REQUEST_ZONE);
    let requests = api.lock().requests.clone();
    let delete_index = requests
        .iter()
        .position(|request| {
            request.starts_with("DELETE /block/v1/zones/fr-par-2/volumes/vol-sbs-root-recorded")
        })
        .expect("cleanup must delete the surviving SBS root");
    assert!(
        requests
            .iter()
            .skip(delete_index + 1)
            .any(|request| request.starts_with("GET /block/v1/zones/fr-par-2/volumes")),
        "cleanup must verify the deleted root is absent after the delete: {requests:?}"
    );
    assert!(
        report.removed.contains(&root),
        "the deleted root must be reported removed: {report:?}"
    );
    assert!(
        !api.block_volume_ids()
            .contains(&String::from("vol-sbs-root-recorded")),
        "the surviving SBS root must be gone from the provider"
    );
}

/// Asserts the failed create recorded its server, SBS root, and dynamic
/// address as owned.
fn assert_create_records_owned_allocations(ledger: &crate::ownership::ResourceLedger) {
    assert_eq!(
        ledger
            .find(ResourceKind::Server, "srv-sbs-recorded")
            .map(|entry| entry.disposition),
        Some(Disposition::Owned),
        "the created server must be recorded for cleanup"
    );
    assert_eq!(
        ledger
            .find(ResourceKind::BlockVolume, "vol-sbs-root-recorded")
            .map(|entry| entry.disposition),
        Some(Disposition::Owned),
        "the create-reported SBS root must be recorded as owned"
    );
    let address = ledger
        .find(ResourceKind::PublicIp, "ip-recorded")
        .expect("the reported dynamic address must be recorded");
    assert_eq!(address.disposition, Disposition::Owned);
    assert_eq!(
        address.resource.ip_dynamic(),
        Some(true),
        "only a dynamic address is owned; a static one is retained"
    );
}

/// Scenario: the provider refuses the power-on after the create response
/// reported a dynamic public address.
///
/// Invariant: the failed-create rollback deletes only the server, cleanup
/// releases the owned address and verifies its absence, and the provider is
/// left with no server, root, or address.
#[rstest]
#[tokio::test]
async fn a_power_on_failure_releases_the_owned_address(
    backend_fixture: ScalewayBackend,
) -> Result<()> {
    let ledger = request_ledger();
    let replies = vec![
        catalogue_reply(),
        image_page(),
        empty_image_page(),
        created_response(),
        block_volume_reply(),
        Reply::new(500, String::from(r#"{"message":"boom"}"#)),
        Reply::new(204, String::new()),
    ];
    let (result, requests) = with_stub(backend_fixture, replies, async |backend| {
        backend.create(&request(), &ledger).await
    })
    .await?;

    let error = result.expect_err("the power-on is rejected");
    assert!(
        matches!(error, ScalewayBackendError::Provider { .. }),
        "{error:?}"
    );
    assert!(
        requests.iter().any(|request| request
            .starts_with("DELETE /instance/v1/zones/fr-par-2/servers/srv-sbs-recorded ")),
        "the rollback must delete the server: {requests:?}"
    );
    assert!(
        !requests.iter().any(|request| request.contains("/ips/")),
        "the rollback delete must leave the address to cleanup: {requests:?}"
    );
    assert_create_records_owned_allocations(&ledger);

    let (api, backend) = fake_after_rollback(&["ip-recorded"], &["vol-sbs-root-recorded"]).await?;
    assert_eq!(api.ip_ids(), vec![String::from("ip-recorded")]);
    assert_eq!(
        api.block_volume_ids(),
        vec![String::from("vol-sbs-root-recorded")]
    );

    let report = backend
        .cleanup(&ledger)
        .await
        .expect("cleanup must release every owned resource");

    assert!(
        report
            .removed
            .contains(&ResourceRef::public_ip("ip-recorded", REQUEST_ZONE, true)),
        "the owned address must be reported removed: {report:?}"
    );
    assert!(
        report
            .removed
            .contains(&ResourceRef::server("srv-sbs-recorded", REQUEST_ZONE)),
        "the server must be reported removed: {report:?}"
    );
    assert!(api.ip_ids().is_empty(), "the owned address must disappear");
    assert!(api.server_ids().is_empty(), "the server must disappear");
    assert_root_deleted_and_verified(&api, &report);
    assert!(
        api.block_volume_ids().is_empty(),
        "the owned boot storage must disappear"
    );
    Ok(())
}

/// Scenario: the provider rejects the cache attachment after the create
/// response reported a dynamic public address.
///
/// Invariant: the rejected attachment leaves the server deletable, the
/// failed-create rollback deletes only the server, and cleanup releases the
/// owned address and root while preserving the configured cache detached.
#[rstest]
#[tokio::test]
async fn an_attachment_failure_releases_the_owned_address_and_preserves_the_cache(
    backend_fixture: ScalewayBackend,
) -> Result<()> {
    let ledger = request_ledger();
    let mut create_request = request();
    create_request.volume_id = Some(String::from("vol-cache"));
    let replies = vec![
        catalogue_reply(),
        image_page(),
        empty_image_page(),
        created_response(),
        block_volume_reply(),
        // The cache family proof: the Instances API misses, both volume-type
        // listing pages are empty, and the Block Storage read finds the volume.
        Reply::new(404, String::from(r#"{"message":"not found"}"#)),
        Reply::new(200, String::from(r#"{"volumes":[]}"#)),
        Reply::new(200, String::from(r#"{"volumes":[]}"#)),
        Reply::new(
            200,
            String::from(
                r#"{"id":"vol-cache","status":"available","zone":"fr-par-2","project_id":"proj"}"#,
            ),
        ),
        Reply::new(400, String::from(r#"{"message":"rejected"}"#)),
        Reply::new(204, String::new()),
    ];
    let (result, requests) = with_stub(backend_fixture, replies, async |backend| {
        backend.create(&create_request, &ledger).await
    })
    .await?;

    let error = result.expect_err("the attachment is rejected");
    assert!(
        matches!(
            error,
            ScalewayBackendError::VolumeAttachmentFailed { ref status, .. } if *status == 400
        ),
        "{error:?}"
    );
    assert!(
        requests.iter().any(|request| request
            .starts_with("DELETE /instance/v1/zones/fr-par-2/servers/srv-sbs-recorded ")),
        "a rejected attachment leaves the server deletable: {requests:?}"
    );
    assert!(
        !requests.iter().any(|request| request.contains("/ips/")),
        "the rollback delete must leave the address to cleanup: {requests:?}"
    );
    assert_create_records_owned_allocations(&ledger);
    assert_eq!(
        ledger
            .find(ResourceKind::BlockVolume, "vol-cache")
            .map(|entry| entry.disposition),
        Some(Disposition::Retained),
        "the configured cache must stay retained, not owned"
    );

    let (api, backend) =
        fake_after_rollback(&["ip-recorded"], &["vol-cache", "vol-sbs-root-recorded"]).await?;
    assert_eq!(api.ip_ids(), vec![String::from("ip-recorded")]);
    assert!(
        api.block_volume_ids()
            .contains(&String::from("vol-sbs-root-recorded"))
    );

    let report = backend
        .cleanup(&ledger)
        .await
        .expect("cleanup must release owned resources and preserve the cache");

    assert!(
        report
            .removed
            .contains(&ResourceRef::public_ip("ip-recorded", REQUEST_ZONE, true)),
        "the owned address must be reported removed: {report:?}"
    );
    assert_root_deleted_and_verified(&api, &report);
    assert_eq!(
        report.preserved_ids(),
        vec!["vol-cache"],
        "the retained cache must be reported preserved"
    );
    assert!(api.ip_ids().is_empty(), "the owned address must disappear");
    assert!(
        api.block_volume_ids() == vec![String::from("vol-cache")],
        "only the retained cache may remain"
    );
    assert!(
        !api.is_attached("vol-cache"),
        "the retained cache must be detached"
    );
    Ok(())
}
