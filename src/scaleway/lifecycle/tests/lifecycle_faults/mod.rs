//! Fault injection after each allocation through the production lifecycle.
//!
//! Each case drives the real `Backend::create` and `Backend::cleanup` against
//! one stateful fake provider, injecting a fault immediately after a different
//! allocation: the server and root volume, a dynamic public address, the cache
//! attachment, user-data upload, power-on, and a lost create response. In
//! every case the provider's postconditions are asserted, not just the returned
//! error: the server, owned boot storage, and any owned public address must
//! disappear, and a configured cache must survive detached.
//!
//! The stateful provider answers the catalogue and image lookups the
//! production create path performs, allocates the dynamic address at create
//! time, and reports the requested root type and capacity. A clean run is
//! included to prove the happy path removes every owned resource through the
//! same provider instance.

use anyhow::Result;
use rstest::rstest;

use super::create_flow::REQUEST_ZONE;
use crate::{
    backend::Backend,
    cleanup::{CleanupFailure, CleanupReport},
    ownership::{Disposition, ResourceKind, ResourceRef},
    scaleway::ScalewayBackendError,
};

mod harness;

use harness::{
    LifecycleHarness,
    assert_delete_then_read,
    assert_never_deleted,
    assert_owned_allocations,
    assert_owned_allocations_without_root,
    assert_provider_empty,
    assert_provider_empty_except_cache,
    assert_removed,
    assert_root_and_address_removed,
    owned_address,
    owned_id,
    owned_root,
    provider_root_id,
    request_with,
    seed_block_cache,
};

/// Scenario: a clean SBS-rooted create followed by cleanup against one
/// stateful provider.
///
/// Invariant: create records the server, SBS root, and dynamic address; the
/// handle carries the verified root; cleanup deletes the server then the root,
/// releases the address, and leaves the provider empty.
#[rstest]
#[tokio::test]
async fn a_clean_lifecycle_removes_every_owned_allocation() -> Result<()> {
    let harness = LifecycleHarness::start().await?;
    harness.api.configure(|knobs| {
        knobs.block_volume_survives_server_delete = true;
        knobs.dynamic_ip_survives_server_delete = true;
    });
    let ledger = super::create_flow::request_ledger();

    let handle = harness
        .create
        .create(&request_with(|_| {}), &ledger)
        .await
        .expect("the fake provider accepts the create");
    let root = handle
        .boot_volume
        .as_ref()
        .map(|allocation| allocation.root.clone())
        .expect("the handle carries the verified root");
    assert_eq!(root.volume_type, crate::boot_volume::BootVolumeType::Sbs);
    assert_eq!(root.size_bytes, 20_000_000_000);
    assert_eq!(harness.api.server_ids(), vec![handle.id.clone()]);
    assert_eq!(harness.api.block_volume_ids(), vec![root.id.clone()]);
    assert_eq!(harness.api.ip_ids().len(), 1);

    let report = harness
        .cleanup
        .cleanup(&ledger)
        .await
        .expect("cleanup removes every owned resource");
    let address = owned_address(&ledger);
    assert_removed(&report, &ResourceRef::server(&handle.id, REQUEST_ZONE));
    assert_removed(&report, &ResourceRef::block_volume(&root.id, REQUEST_ZONE));
    assert_removed(
        &report,
        &ResourceRef::public_ip(&address, REQUEST_ZONE, true),
    );
    assert_delete_then_read(
        &harness.api,
        &format!("/block/v1/zones/{REQUEST_ZONE}/volumes/{}", root.id),
    );
    assert_delete_then_read(
        &harness.api,
        &format!("/instance/v1/zones/{REQUEST_ZONE}/ips/{address}"),
    );
    assert_provider_empty(&harness.api);
    Ok(())
}

/// Scenario: user-data upload is rejected after the server and address exist.
///
/// Invariant: the failed-create rollback deletes only the server, leaving the
/// surviving SBS root and dynamic address for cleanup, which deletes the root,
/// releases the address, and leaves the provider empty.
#[rstest]
#[tokio::test]
async fn a_rejected_user_data_upload_leaves_storage_and_address_for_cleanup() -> Result<()> {
    let harness = LifecycleHarness::start().await?;
    harness.api.configure(|knobs| {
        knobs.deny_user_data = true;
        knobs.block_volume_survives_server_delete = true;
        knobs.dynamic_ip_survives_server_delete = true;
    });
    let ledger = super::create_flow::request_ledger();
    let request = request_with(|request| {
        request.cloud_init_user_data = Some(String::from("#cloud-config\npackages: [jq]\n"));
    });

    let error = harness
        .create
        .create(&request, &ledger)
        .await
        .expect_err("the user-data upload is rejected");
    assert!(
        matches!(error, ScalewayBackendError::UserDataFailed { .. }),
        "{error:?}"
    );
    assert_owned_allocations(&ledger);
    let root = owned_root(&ledger);
    let address = owned_address(&ledger);
    assert_eq!(harness.api.server_ids(), Vec::<String>::new());
    assert_eq!(harness.api.block_volume_ids(), vec![root.clone()]);
    assert_eq!(harness.api.ip_ids(), vec![address.clone()]);

    let report = harness
        .cleanup
        .cleanup(&ledger)
        .await
        .expect("cleanup removes the surviving root and address");
    assert_root_and_address_removed(&harness, &report, &root, &address);
    Ok(())
}

/// Scenario: the cache attachment is rejected with a client error after the
/// server, SBS root, and dynamic address exist.
///
/// Invariant: a rejected PATCH leaves the server deletable, the rollback
/// deletes only the server, cleanup deletes the root and releases the address,
/// and the retained cache survives detached.
#[rstest]
#[tokio::test]
async fn a_rejected_cache_attachment_keeps_the_cache_detached() -> Result<()> {
    let harness = LifecycleHarness::start().await?;
    seed_block_cache(&harness.api, "vol-cache");
    harness.api.configure(|knobs| {
        knobs.reject_volume_attach = true;
        knobs.block_volume_survives_server_delete = true;
        knobs.dynamic_ip_survives_server_delete = true;
    });
    let ledger = super::create_flow::request_ledger();
    let request = request_with(|request| {
        request.volume_id = Some(String::from("vol-cache"));
    });

    let error = harness
        .create
        .create(&request, &ledger)
        .await
        .expect_err("the cache attachment is rejected");
    assert!(
        matches!(
            error,
            ScalewayBackendError::VolumeAttachmentFailed { status: 400, .. }
        ),
        "{error:?}"
    );
    assert_owned_allocations(&ledger);
    let root = owned_root(&ledger);
    assert_eq!(
        ledger
            .find(ResourceKind::BlockVolume, "vol-cache")
            .map(|entry| entry.disposition),
        Some(Disposition::Retained),
        "the cache must stay retained, not owned"
    );
    assert_eq!(harness.api.server_ids(), Vec::<String>::new());
    assert!(
        !harness.api.is_attached("vol-cache"),
        "the PATCH was rejected"
    );

    let report = harness
        .cleanup
        .cleanup(&ledger)
        .await
        .expect("cleanup removes the root and address while preserving the cache");
    assert_removed(&report, &ResourceRef::block_volume(&root, REQUEST_ZONE));
    assert_eq!(report.preserved_ids(), vec!["vol-cache"]);
    assert!(
        harness.api.block_volume_ids() == vec![String::from("vol-cache")],
        "only the retained cache may remain: {:?}",
        harness.api.block_volume_ids()
    );
    assert!(!harness.api.is_attached("vol-cache"));
    assert_eq!(harness.api.server_ids(), Vec::<String>::new());
    assert_eq!(harness.api.ip_ids(), Vec::<String>::new());
    assert_delete_then_read(
        &harness.api,
        &format!("/block/v1/zones/{REQUEST_ZONE}/volumes/{root}"),
    );
    assert_never_deleted(
        &harness.api,
        &format!("/block/v1/zones/{REQUEST_ZONE}/volumes/vol-cache"),
    );
    Ok(())
}

/// Scenario: the provider rejects the requested boot capacity at creation.
///
/// Invariant: the root check fails before the cache step, the rollback deletes
/// the server, and cleanup removes the substituted root and owned address.
#[rstest]
#[tokio::test]
async fn a_substituted_root_capacity_is_removed_after_the_create_fails() -> Result<()> {
    let harness = LifecycleHarness::start().await?;
    harness.api.configure(|knobs| {
        knobs.wrong_root_size = true;
        knobs.block_volume_survives_server_delete = true;
        knobs.dynamic_ip_survives_server_delete = true;
    });
    let ledger = super::create_flow::request_ledger();

    let error = harness
        .create
        .create(&request_with(|_| {}), &ledger)
        .await
        .expect_err("a 10 GB root must not pass the 20 GB plan");
    assert!(
        matches!(error, ScalewayBackendError::BootVolumeMismatch(_)),
        "{error:?}"
    );
    assert_owned_allocations(&ledger);
    let root = owned_root(&ledger);
    let address = owned_address(&ledger);
    assert_eq!(harness.api.server_ids(), Vec::<String>::new());
    assert_eq!(harness.api.block_volume_ids(), vec![root.clone()]);
    assert_eq!(harness.api.ip_ids(), vec![address.clone()]);

    let report = harness
        .cleanup
        .cleanup(&ledger)
        .await
        .expect("cleanup removes the substituted root and owned address");
    assert_root_and_address_removed(&harness, &report, &root, &address);
    Ok(())
}

/// Scenario: the provider rejects power-on after the cache is attached.
///
/// Invariant: the power-on failure detaches and verifies the cache, deletes
/// the server, and cleanup removes the surviving SBS root and owned address
/// while the cache survives detached.
#[rstest]
#[tokio::test]
async fn a_power_on_failure_detaches_the_cache_and_removes_owned_storage() -> Result<()> {
    let harness = LifecycleHarness::start().await?;
    seed_block_cache(&harness.api, "vol-cache");
    harness.api.configure(|knobs| {
        knobs.fail_power_on = true;
        knobs.block_volume_survives_server_delete = true;
        knobs.dynamic_ip_survives_server_delete = true;
    });
    let ledger = super::create_flow::request_ledger();
    let request = request_with(|request| {
        request.volume_id = Some(String::from("vol-cache"));
    });

    let error = harness
        .create
        .create(&request, &ledger)
        .await
        .expect_err("the power-on is rejected");
    assert!(
        matches!(error, ScalewayBackendError::Provider { .. }),
        "{error:?}"
    );
    assert_owned_allocations(&ledger);
    let root = owned_root(&ledger);
    assert_eq!(harness.api.server_ids(), Vec::<String>::new());
    assert!(
        !harness.api.is_attached("vol-cache"),
        "the cache was detached"
    );

    let report = harness
        .cleanup
        .cleanup(&ledger)
        .await
        .expect("cleanup removes the root and address while preserving the cache");
    assert_removed(&report, &ResourceRef::block_volume(&root, REQUEST_ZONE));
    assert_eq!(report.preserved_ids(), vec!["vol-cache"]);
    assert!(!harness.api.is_attached("vol-cache"));
    assert_provider_empty_except_cache(&harness.api);
    Ok(())
}

/// Scenario: the create response is lost after the provider applied the
/// create, and the operator later supplies the verified root identifier.
///
/// Invariant: create records the server and address, marks the root unproven,
/// and never deletes the server; once the operator resolves the root, cleanup
/// finds the recorded server, deletes it, deletes the SBS root, and releases
/// the address, leaving the provider empty.
#[rstest]
#[tokio::test]
async fn a_lost_create_response_waits_for_root_resolution_then_cleans_up() -> Result<()> {
    let harness = LifecycleHarness::start().await?;
    harness.api.configure(|knobs| {
        knobs.drop_create_response = true;
        knobs.block_volume_survives_server_delete = true;
        knobs.dynamic_ip_survives_server_delete = true;
    });
    let ledger = super::create_flow::request_ledger();

    let error = harness
        .create
        .create(&request_with(|_| {}), &ledger)
        .await
        .expect_err("a lost create response cannot settle");
    assert!(
        matches!(error, ScalewayBackendError::AllocationOutcomeUnknown { .. }),
        "{error:?}"
    );
    assert!(
        ledger.has_unproven_root(),
        "a server recovered by tag has no create-time root evidence"
    );
    assert_owned_allocations_without_root(&ledger);
    assert_eq!(harness.api.server_ids().len(), 1);
    assert_eq!(harness.api.block_volume_ids().len(), 1);
    assert_eq!(harness.api.ip_ids().len(), 1);
    let server = owned_id(&ledger, ResourceKind::Server);
    let root = provider_root_id(&harness.api);
    let address = owned_address(&ledger);

    let blocked: CleanupFailure = harness
        .cleanup
        .cleanup(&ledger)
        .await
        .expect_err("an unproven root blocks server deletion");
    assert!(
        blocked
            .residual
            .iter()
            .any(|residual| residual.resource.id() == server),
        "{blocked:?}"
    );
    let blocked_requests = harness.api.lock().requests.clone();
    assert!(
        !blocked_requests.iter().any(|request| {
            request.starts_with("DELETE ")
                && (request.contains("/servers/") || request.contains("/volumes/"))
        }),
        "an unproven root must not delete the server or its storage: {blocked_requests:?}"
    );
    assert_eq!(
        harness.api.server_ids(),
        vec![server.clone()],
        "the blocked server must remain present"
    );

    ledger
        .resolve_unproven_root(&root)
        .expect("the operator supplies the verified root");
    assert!(!ledger.has_unproven_root());

    let report: CleanupReport = harness
        .cleanup
        .cleanup(&ledger)
        .await
        .expect("cleanup removes the recorded server, root, and address");
    assert_removed(&report, &ResourceRef::server(&server, REQUEST_ZONE));
    assert_root_and_address_removed(&harness, &report, &root, &address);
    Ok(())
}
