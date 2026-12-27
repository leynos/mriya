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
    ToggleSink,
    backend_fixture,
    cleanup_flow::{
        CACHE_VOLUME,
        NO_CONTENT,
        NO_SERVERS,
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
    ownership::{
        AllocationScope,
        Disposition,
        LedgerSink,
        ResourceKind,
        ResourceLedger,
        ResourceRef,
    },
    scaleway::ScalewayBackend,
};

/// A server with no attached volumes and one dynamic public address.
const SERVER_WITH_DYNAMIC_IP: &str = concat!(
    r#"{"server":{"id":"srv-1","zone":"zone","project":"proj","state":"stopped","#,
    r#""tags":[],"allowed_actions":[],"volumes":{},"#,
    r#""public_ips":[{"id":"ip-1","address":"10.0.0.1","dynamic":true}]}}"#,
);

/// An empty page for the public IP listing.
const NO_IPS: &str = r#"{"ips":[]}"#;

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
    let replies = vec![
        Reply::new(200, SERVER_WITH_CACHE),
        // The failed write leaves the first planned volume in memory, and the
        // final preservation check still verifies it through the provider.
        Reply::new(200, ROOT_VOLUME),
    ];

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

/// The replies a failing retry consumes: the server read and the IP cleanup.
fn failing_retry_replies() -> Vec<Reply> {
    vec![
        Reply::new(200, SERVER_WITH_DYNAMIC_IP),
        Reply::new(404, "gone"),
        Reply::new(200, NO_IPS),
    ]
}

/// The replies a successful cleanup consumes for a server with no volumes.
fn successful_cleanup_replies() -> Vec<Reply> {
    vec![
        Reply::new(200, SERVER_WITH_DYNAMIC_IP),
        Reply::new(200, SERVER_WITH_DYNAMIC_IP),
        Reply::new(200, SERVER_WITH_DYNAMIC_IP),
        Reply::new(200, SERVER_WITH_DYNAMIC_IP),
        Reply::new(204, NO_CONTENT),
        Reply::new(404, "gone"),
        Reply::new(200, NO_SERVERS),
        Reply::new(404, "gone"),
        Reply::new(200, NO_IPS),
    ]
}

/// Scenario: a dynamic IP was written to memory but not the journal, and
/// cleanup runs twice while the journal still rejects writes.
///
/// Invariant: each retry plans the memory-only IP again, fails before the
/// server delete, and sends no DELETE; once the sink accepts writes the retry
/// persists the IP durably before removing the server.
#[rstest]
#[tokio::test]
async fn a_memory_only_ip_blocks_server_delete_until_the_retry_persists_it() -> Result<()> {
    let sink = Arc::new(ToggleSink::new());
    let ledger = ResourceLedger::with_sink(
        AllocationScope::new("zone", "proj"),
        Arc::clone(&sink) as Arc<dyn LedgerSink>,
    );
    ledger
        .record_durable(ResourceRef::server("srv-1", "zone"), Disposition::Owned)
        .expect("the server is durable before the sink fails");
    sink.set_failing(true);
    assert!(
        ledger
            .record_durable(
                ResourceRef::public_ip("ip-1", "zone", true),
                Disposition::Owned,
            )
            .is_err(),
        "the failing sink leaves the address memory-only"
    );
    assert!(
        ledger
            .durable_entry(ResourceKind::PublicIp, "ip-1")
            .is_none()
    );

    for attempt in 0..2 {
        let (result, requests) =
            cleanup_with(backend_fixture(), &ledger, failing_retry_replies()).await?;
        let failure = result.expect_err("an unpersisted IP blocks the server delete");
        assert!(
            failure.residual.iter().any(|residual| {
                residual.resource.id() == "srv-1"
                    && residual.cause.contains("could not be recorded")
            }),
            "attempt {attempt}: {failure:?}"
        );
        assert!(
            !requests
                .iter()
                .any(|request| request.starts_with("DELETE /instance/v1/zones/zone/servers/")),
            "attempt {attempt}: the server must not be deleted: {requests:?}"
        );
        assert!(
            ledger
                .durable_entry(ResourceKind::PublicIp, "ip-1")
                .is_none(),
            "attempt {attempt}: the IP is still not durable"
        );
    }

    sink.set_failing(false);
    let (result, requests) =
        cleanup_with(backend_fixture(), &ledger, successful_cleanup_replies()).await?;
    let report = result.expect("the recovered sink persists the IP and cleanup removes the server");
    assert!(
        report
            .removed
            .contains(&ResourceRef::server("srv-1", "zone"))
    );
    assert_eq!(
        ledger
            .durable_entry(ResourceKind::PublicIp, "ip-1")
            .map(|entry| entry.disposition),
        Some(Disposition::Owned)
    );
    assert!(
        requests
            .iter()
            .any(|request| request.starts_with("DELETE /instance/v1/zones/zone/servers/srv-1")),
        "the server is deleted only after the IP is durable: {requests:?}"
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
