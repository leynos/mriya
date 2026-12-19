//! Cleanup reports unverified state instead of claiming success.
//!
//! A detach that cannot be applied keeps the server: deleting it could delete
//! a preserved volume. A rejected delete, a server that survives deletion, and
//! a refused or contradictory read are all residue, and cleanup says so.

use std::sync::Arc;

use anyhow::Result;
use rstest::rstest;

use super::{
    FailingSink,
    backend_fixture,
    cleanup_flow::{
        CACHE_VOLUME,
        NO_CONTENT,
        NO_VOLUMES,
        ROOT_VOLUME,
        SERVER_WITH_CACHE,
        SERVER_WITHOUT_CACHE,
        cleanup_with,
        server_ledger,
    },
    http_stub::Reply,
};
use crate::{
    ownership::{AllocationScope, Disposition, ResourceLedger, ResourceRef},
    scaleway::ScalewayBackend,
};

/// The replies after a server step that cleanup could not settle: the owned
/// root volume is still deleted and the cache is still verified preserved.
fn tail_after_server() -> Vec<Reply> {
    vec![
        Reply::new(200, ROOT_VOLUME),
        Reply::new(204, NO_CONTENT),
        Reply::new(404, "gone"),
        Reply::new(200, NO_VOLUMES),
        Reply::new(200, NO_VOLUMES),
        Reply::new(200, CACHE_VOLUME),
    ]
}

#[rstest]
#[tokio::test]
async fn a_rejected_detach_keeps_the_server_and_reports_the_cache(
    backend_fixture: ScalewayBackend,
) -> Result<()> {
    let ledger = server_ledger();
    let mut replies = vec![
        Reply::new(200, SERVER_WITH_CACHE),
        Reply::new(200, SERVER_WITH_CACHE),
        Reply::new(200, SERVER_WITH_CACHE),
        Reply::new(400, "detach rejected"),
    ];
    replies.extend(tail_after_server());

    let (result, requests) = cleanup_with(backend_fixture, &ledger, replies).await?;
    let failure = result.expect_err("an unverified detach is residue");

    assert!(
        failure
            .residual
            .iter()
            .any(|residual| residual.cause.contains("may remain attached")),
        "{failure:?}"
    );
    assert!(
        failure
            .residual
            .iter()
            .any(|residual| residual.resource.id() == "vol-cache"
                && residual.cause.contains("detach failed")),
        "{failure:?}"
    );
    // The server was never deleted.
    assert!(
        !requests
            .iter()
            .any(|request| request.starts_with("DELETE /instance/v1/zones/zone/servers/")),
        "{requests:?}"
    );
    Ok(())
}

#[rstest]
#[tokio::test]
async fn a_rejected_server_delete_is_reported(backend_fixture: ScalewayBackend) -> Result<()> {
    let ledger = server_ledger();
    let mut replies = vec![
        Reply::new(200, SERVER_WITH_CACHE),
        Reply::new(200, SERVER_WITH_CACHE),
        Reply::new(200, SERVER_WITH_CACHE),
        Reply::new(200, "{}"),
        Reply::new(200, SERVER_WITHOUT_CACHE),
        Reply::new(500, "provider error"),
    ];
    replies.extend(tail_after_server());

    let (result, _requests) = cleanup_with(backend_fixture, &ledger, replies).await?;
    let failure = result.expect_err("a failed delete is residue");

    assert!(
        failure
            .residual
            .iter()
            .any(|residual| residual.cause.contains("delete failed")),
        "{failure:?}"
    );
    Ok(())
}

#[rstest]
#[tokio::test]
async fn a_server_still_present_after_delete_is_reported(
    backend_fixture: ScalewayBackend,
) -> Result<()> {
    let ledger = server_ledger();
    let mut replies = vec![
        Reply::new(200, SERVER_WITH_CACHE),
        Reply::new(200, SERVER_WITH_CACHE),
        Reply::new(200, SERVER_WITH_CACHE),
        Reply::new(200, "{}"),
        Reply::new(200, SERVER_WITHOUT_CACHE),
        Reply::new(204, NO_CONTENT),
        Reply::new(200, SERVER_WITH_CACHE),
    ];
    replies.extend(tail_after_server());

    let (result, _requests) = cleanup_with(backend_fixture, &ledger, replies).await?;
    let failure = result.expect_err("a surviving server is residue");

    assert!(
        failure
            .residual
            .iter()
            .any(|residual| residual.cause.contains("still present after deletion")),
        "{failure:?}"
    );
    Ok(())
}

/// Scenario: an attachment's classification cannot be written to the journal.
///
/// Invariant: cleanup names the server itself as residual, not only a detached
/// cause, and sends no DELETE, because deleting it could destroy the volume it
/// could not durably record.
#[rstest]
#[tokio::test]
async fn an_unrecordable_attachment_names_the_server_as_residual(
    backend_fixture: ScalewayBackend,
) -> Result<()> {
    let ledger =
        ResourceLedger::with_sink(AllocationScope::new("zone", "proj"), Arc::new(FailingSink));
    ledger.record_tolerant(ResourceRef::server("srv-1", "zone"), Disposition::Owned);
    let replies = vec![Reply::new(200, SERVER_WITH_CACHE)];

    let (result, requests) = cleanup_with(backend_fixture, &ledger, replies).await?;
    let failure = result.expect_err("an unwritable classification is residue");

    assert!(
        failure.residual.iter().any(|residual| {
            residual.resource.id() == "srv-1" && residual.cause.contains("could not be recorded")
        }),
        "{failure:?}"
    );
    assert!(
        !requests
            .iter()
            .any(|request| request.starts_with("DELETE /instance/v1/zones/zone/servers/")),
        "the server must not be deleted: {requests:?}"
    );
    Ok(())
}

#[rstest]
#[tokio::test]
async fn a_denied_server_read_is_reported(backend_fixture: ScalewayBackend) -> Result<()> {
    let ledger = server_ledger();
    let mut replies = vec![Reply::new(403, "denied")];
    replies.extend(tail_after_server());

    let (result, _requests) = cleanup_with(backend_fixture, &ledger, replies).await?;
    let failure = result.expect_err("a denial cannot prove the server gone");

    assert!(
        failure
            .residual
            .iter()
            .any(|residual| residual.resource.id() == "srv-1" && residual.cause.contains("denied")),
        "{failure:?}"
    );
    Ok(())
}

#[rstest]
#[tokio::test]
async fn a_server_read_for_another_identifier_is_reported(
    backend_fixture: ScalewayBackend,
) -> Result<()> {
    let ledger = server_ledger();
    let mut replies = vec![Reply::new(
        200,
        r#"{"server":{"id":"other","zone":"zone","project":"proj","state":"stopped"}}"#,
    )];
    replies.extend(tail_after_server());

    let (result, _requests) = cleanup_with(backend_fixture, &ledger, replies).await?;
    let failure = result.expect_err("a mismatched identity is residue");

    assert!(
        failure
            .residual
            .iter()
            .any(|residual| residual.cause.contains("returned other")),
        "{failure:?}"
    );
    Ok(())
}
