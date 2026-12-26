//! Cleanup while a cache attachment request may still commit.
//!
//! A timed-out attachment PATCH can commit after any read-back. These cases pin
//! that cleanup keeps the server while the cache is unobserved, and resolves the
//! uncertainty only after the cache is observed attached and a detach is
//! verified.

use anyhow::Result;
use rstest::rstest;

use super::{
    backend_fixture,
    cleanup_flow::{
        CACHE_VOLUME,
        NO_SERVERS,
        NO_VOLUMES,
        ROOT_VOLUME,
        SERVER_WITHOUT_CACHE,
        cleanup_with,
        server_ledger,
    },
    http_stub::Reply,
};
use crate::{ownership::ResourceRef, scaleway::ScalewayBackend};

/// A cleanup whose final server read omits the cache cannot delete the server:
/// the outstanding PATCH may commit after that read.
#[rstest]
#[tokio::test]
async fn a_patch_that_commits_after_the_final_read_cannot_let_cleanup_delete(
    backend_fixture: ScalewayBackend,
) -> Result<()> {
    let ledger = server_ledger();
    ledger
        .mark_attachment_uncertain("vol-cache")
        .expect("the in-memory ledger records the uncertainty");
    // Both server reads omit the cache: the attachment has not been observed
    // yet, so the server must be retained. The root volume still cleans up.
    let replies = vec![
        Reply::new(200, SERVER_WITHOUT_CACHE),
        Reply::new(200, SERVER_WITHOUT_CACHE),
        Reply::new(200, ROOT_VOLUME),
        Reply::new(204, ""),
        Reply::new(404, "gone"),
        Reply::new(200, NO_VOLUMES),
        Reply::new(200, NO_VOLUMES),
        Reply::new(200, CACHE_VOLUME),
    ];

    let (result, requests) = cleanup_with(backend_fixture, &ledger, replies).await?;
    let failure = result.expect_err("the ambiguous server must remain residual");

    assert!(
        failure.residual.iter().any(|residual| {
            residual.resource.id() == "srv-1"
                && residual.cause.contains("attachment outcome is uncertain")
        }),
        "{failure:?}"
    );
    assert!(
        !requests
            .iter()
            .any(|request| request.starts_with("DELETE /instance/v1/zones/zone/servers/")),
        "the server must not be deleted while the attachment may commit: {requests:?}"
    );
    assert_eq!(
        ledger.attachment_uncertain().as_deref(),
        Some("vol-cache"),
        "the uncertainty must survive for recovery to retry"
    );
    Ok(())
}

/// Observing the cache attached, then detaching and verifying it, resolves the
/// uncertainty and allows the server delete.
#[rstest]
#[tokio::test]
async fn a_verified_detach_resolves_the_uncertainty(
    backend_fixture: ScalewayBackend,
) -> Result<()> {
    let ledger = server_ledger();
    ledger
        .mark_attachment_uncertain("vol-cache")
        .expect("the in-memory ledger records the uncertainty");
    let replies = vec![
        Reply::new(200, super::cleanup_flow::SERVER_WITH_CACHE),
        Reply::new(200, super::cleanup_flow::SERVER_WITH_CACHE),
        Reply::new(200, super::cleanup_flow::SERVER_WITH_CACHE),
        Reply::new(200, "{}"),
        Reply::new(200, SERVER_WITHOUT_CACHE),
        Reply::new(204, ""),
        Reply::new(404, "gone"),
        Reply::new(200, NO_SERVERS),
        Reply::new(200, ROOT_VOLUME),
        Reply::new(204, ""),
        Reply::new(404, "gone"),
        Reply::new(200, NO_VOLUMES),
        Reply::new(200, NO_VOLUMES),
        Reply::new(200, CACHE_VOLUME),
    ];

    let (result, requests) = cleanup_with(backend_fixture, &ledger, replies).await?;
    let report = result.expect("cleanup resolves the uncertainty after verified detach");

    assert_eq!(
        report.removed,
        vec![
            ResourceRef::server("srv-1", "zone"),
            ResourceRef::instance_volume("vol-root", "zone"),
        ]
    );
    assert_eq!(
        report.preserved,
        vec![ResourceRef::instance_volume("vol-cache", "zone")]
    );
    assert!(
        requests
            .iter()
            .any(|request| request.starts_with("DELETE /instance/v1/zones/zone/servers/")),
        "the resolved server must be deleted: {requests:?}"
    );
    assert_eq!(
        ledger.attachment_uncertain(),
        None,
        "the uncertainty marker must be cleared after the detach is verified"
    );
    Ok(())
}
