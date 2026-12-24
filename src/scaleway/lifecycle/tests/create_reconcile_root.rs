//! Create-time root provenance when an ambiguous create is reconciled by tag.
//!
//! A server recovered by allocation tag was not read from the create response,
//! so its later attachment map is not create-time evidence. These loopback
//! cases pin that a replacement volume occupying slot zero is never recorded as
//! owned, that the create reports the allocation unknown, and that cleanup keeps
//! the server and replacement while the root remains unproven.

use anyhow::Result;
use rstest::rstest;

use super::{
    backend_fixture,
    base_request,
    cleanup_flow::cleanup_with,
    create_flow_recovery::server_read,
    http_stub::{Reply, with_stub},
    instances::local_plan,
    resolved_boot,
    test_ledger,
};
use crate::{
    ownership::{Disposition, ResourceKind, ResourceLedger},
    scaleway::ScalewayBackendError,
};

/// A listing page naming `id` with `tag` in the ledger's scope.
fn listing_page(tag: &str, id: &str) -> Reply {
    Reply::new(
        200,
        serde_json::json!({
            "servers": [{
                "id": id,
                "zone": "zone",
                "project": "proj",
                "state": "stopped",
                "tags": [tag],
            }]
        })
        .to_string(),
    )
}

/// The empty server listing that ends tag pagination.
fn empty_page() -> Reply { Reply::new(200, r#"{"servers":[]}"#) }

/// A reconciled server whose slot-zero volume is a replacement root.
fn server_with_replacement(id: &str) -> Reply {
    Reply::new(
        200,
        serde_json::json!({
            "server": {
                "id": id,
                "zone": "zone",
                "project": "proj",
                "state": "stopped",
                "allowed_actions": ["poweron"],
                "volumes": {
                    "0": {
                        "id": "vol-replacement",
                        "size": 20_000_000_000_u64,
                        "volume_type": "l_ssd",
                        "boot": true
                    }
                }
            }
        })
        .to_string(),
    )
}

/// Runs cleanup for the reconciled server and checks it stays blocked.
async fn clean_reconciled_server(ledger: &ResourceLedger) -> Result<()> {
    let replies = vec![server_read("srv-reconciled")];
    let (cleaned, cleanup_requests) = cleanup_with(backend_fixture(), ledger, replies).await?;
    let failure = cleaned.expect_err("an unproven root must block cleanup");

    assert!(
        failure
            .causes
            .iter()
            .any(|cause| cause.contains("create-time root volume could not be proven")),
        "{failure:?}"
    );
    assert!(
        failure.residual.iter().any(|residual| {
            residual.resource.id() == "srv-reconciled"
                && residual.resource.zone() == "zone"
                && residual
                    .cause
                    .contains("retained while the create-time root volume is unproven")
        }),
        "the blocked server must be named with its zone: {failure:?}"
    );
    assert!(
        !cleanup_requests
            .iter()
            .any(|request| request.starts_with("DELETE ")),
        "the server and replacement must not be deleted: {cleanup_requests:?}"
    );
    Ok(())
}

/// Scenario: a 502 create is reconciled by tag and the re-read reports a
/// replacement volume in slot zero.
///
/// Invariant: the server is recorded without inventing root ownership or
/// create-time evidence, the create reports the allocation unknown, and cleanup
/// keeps the server and replacement while the root remains unproven.
#[rstest]
#[tokio::test]
async fn a_reconciled_create_keeps_an_unproven_root_and_blocks_cleanup() -> Result<()> {
    let ledger = test_ledger();
    let tag = ledger.tag().as_str().to_owned();
    let create_replies = vec![
        Reply::new(502, r#"{"message":"bad gateway"}"#),
        listing_page(&tag, "srv-reconciled"),
        empty_page(),
        server_with_replacement("srv-reconciled"),
    ];

    let (result, requests) = with_stub(backend_fixture(), create_replies, async |backend| {
        backend
            .create_with_resolved_image(
                &base_request(),
                &resolved_boot("img-test", &local_plan()),
                &ledger,
            )
            .await
    })
    .await?;
    let error = result.expect_err("a reconciled server has unproven create-time root evidence");
    assert!(
        matches!(
            error,
            ScalewayBackendError::AllocationOutcomeUnknown { ref detail, .. }
                if detail.contains("create-time root volume could not be proven")
        ),
        "{error:?}"
    );
    assert_eq!(ledger.reported_root_id(), None);
    assert!(ledger.has_unproven_root());
    assert!(
        ledger
            .find(ResourceKind::InstanceVolume, "vol-replacement")
            .is_none()
            && ledger
                .find(ResourceKind::BlockVolume, "vol-replacement")
                .is_none(),
        "a reconciled listing must not record its slot-zero volume: {requests:?}"
    );
    assert_eq!(
        ledger
            .find(ResourceKind::Server, "srv-reconciled")
            .map(|entry| entry.disposition),
        Some(Disposition::Owned)
    );

    clean_reconciled_server(&ledger).await
}
