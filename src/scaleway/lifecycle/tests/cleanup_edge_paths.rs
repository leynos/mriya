//! Cleanup branches that report residue instead of claiming success.
//!
//! A refused action, an unreadable presence check, or a volume that cannot be
//! confirmed gone must all surface as residual state. These cases drive each
//! branch through the loopback API so the report wording and the decision to
//! continue are both pinned.

use anyhow::Result;
use rstest::rstest;

use super::{
    backend_fixture,
    cleanup_flow::{
        CACHE_VOLUME,
        NO_CONTENT,
        NO_SERVERS,
        NO_VOLUMES,
        ROOT_VOLUME,
        SERVER_WITH_CACHE,
        SERVER_WITHOUT_CACHE,
        cleanup_unchecked,
        cleanup_with,
        ledger_with,
    },
    http_stub::Reply,
};
use crate::{
    ownership::{Disposition, ResourceRef},
    scaleway::ScalewayBackend,
};

/// A server with no volumes attached, reporting the map explicitly.
const BARE_SERVER: &str = concat!(
    r#"{"server":{"id":"srv-1","zone":"zone","project":"proj","state":"stopped","#,
    r#""volumes":{}}}"#,
);

/// The same server still running.
const BARE_SERVER_RUNNING: &str =
    r#"{"server":{"id":"srv-1","zone":"zone","project":"proj","state":"running"}}"#;

#[rstest]
#[tokio::test]
async fn a_refused_power_off_is_residual(backend_fixture: ScalewayBackend) -> Result<()> {
    let ledger = ledger_with(&[(ResourceRef::server("srv-1", "zone"), Disposition::Owned)]);
    let replies = vec![
        Reply::new(200, BARE_SERVER_RUNNING),
        Reply::new(500, "action refused"),
    ];

    let result = cleanup_unchecked(backend_fixture, &ledger, replies).await?;
    let failure = result.expect_err("a server that cannot stop is residue");

    assert!(
        failure
            .residual
            .iter()
            .any(|residual| residual.cause.contains("power off failed")),
        "{failure:?}"
    );
    Ok(())
}

#[rstest]
#[tokio::test]
async fn a_server_that_vanishes_before_the_refresh_is_confirmed_absent(
    backend_fixture: ScalewayBackend,
) -> Result<()> {
    let ledger = ledger_with(&[(ResourceRef::server("srv-1", "zone"), Disposition::Owned)]);
    // A 404 is evidence, not proof: the refresh's 404 is followed by an
    // identity-checked presence read and a confirming listing, and no DELETE
    // is aimed at a server the provider says is not there.
    let replies = vec![
        Reply::new(200, BARE_SERVER),
        Reply::new(404, "gone"),
        Reply::new(404, "gone"),
        Reply::new(200, NO_SERVERS),
    ];

    let (result, requests) = cleanup_with(backend_fixture, &ledger, replies).await?;
    let report = result.expect("the vanished server is verified absent");

    assert_eq!(report.removed, vec![ResourceRef::server("srv-1", "zone")]);
    assert!(
        !requests
            .iter()
            .any(|request| request.starts_with("DELETE /instance/v1/zones/zone/servers/")),
        "a listing that proves absence needs no delete: {requests:?}"
    );
    Ok(())
}

#[rstest]
#[tokio::test]
async fn a_detach_that_finds_the_server_gone_still_verifies_absence(
    backend_fixture: ScalewayBackend,
) -> Result<()> {
    let ledger = ledger_with(&[
        (ResourceRef::server("srv-1", "zone"), Disposition::Owned),
        (
            ResourceRef::instance_volume("vol-cache", "zone"),
            Disposition::Retained,
        ),
    ]);
    // The create response reported `vol-root` as the server's root, so the
    // untagged server's unrecorded root is still proven owned and deleted.
    ledger
        .record_creation_durable(Vec::new(), Some("vol-root"))
        .expect("the in-memory ledger persists");
    let replies = vec![
        // The reported root resolves as an Instances volume through both
        // presence reads before any server teardown starts.
        Reply::new(200, ROOT_VOLUME),
        Reply::new(404, "gone"),
        Reply::new(200, NO_VOLUMES),
        Reply::new(200, SERVER_WITH_CACHE),
        Reply::new(200, SERVER_WITH_CACHE),
        // The detach's own read finds the server gone, so no PATCH is sent.
        Reply::new(404, "gone"),
        // Absence is confirmed by a presence read and its listing, not the 404.
        Reply::new(404, "gone"),
        Reply::new(200, NO_SERVERS),
        Reply::new(200, ROOT_VOLUME),
        Reply::new(204, NO_CONTENT),
        Reply::new(404, "gone"),
        Reply::new(200, NO_VOLUMES),
        Reply::new(200, NO_VOLUMES),
        Reply::new(200, CACHE_VOLUME),
    ];

    let (result, requests) = cleanup_with(backend_fixture, &ledger, replies).await?;
    let report = result.expect("a vanished server leaves no attachment behind");

    assert!(
        report
            .removed
            .contains(&ResourceRef::server("srv-1", "zone"))
    );
    assert_eq!(
        report.preserved,
        vec![ResourceRef::instance_volume("vol-cache", "zone")]
    );
    assert!(
        !requests
            .iter()
            .any(|request| request.starts_with("DELETE /instance/v1/zones/zone/servers/")),
        "a listing that proves absence needs no delete: {requests:?}"
    );
    Ok(())
}

/// Scenario: a detach reports the server missing, but presence still finds it.
///
/// Invariant: the teardown restarts from the verified presence read, detaches
/// the preserved cache, and only then deletes the server, so a stale 404 in the
/// detach path cannot leave the cache attached to a deleted server.
#[rstest]
#[tokio::test]
async fn a_detach_that_finds_a_present_server_is_restarted(
    backend_fixture: ScalewayBackend,
) -> Result<()> {
    let ledger = ledger_with(&[
        (ResourceRef::server("srv-1", "zone"), Disposition::Owned),
        (
            ResourceRef::instance_volume("vol-root", "zone"),
            Disposition::Owned,
        ),
        (
            ResourceRef::instance_volume("vol-cache", "zone"),
            Disposition::Retained,
        ),
    ]);
    let replies = vec![
        Reply::new(200, SERVER_WITH_CACHE),
        Reply::new(200, SERVER_WITH_CACHE),
        // The detach's own read finds the server gone, so no PATCH is sent.
        Reply::new(404, "gone"),
        // Presence still finds it, so the teardown restarts and detaches.
        Reply::new(200, SERVER_WITH_CACHE),
        Reply::new(200, SERVER_WITH_CACHE),
        Reply::new(200, SERVER_WITH_CACHE),
        Reply::new(200, "{}"),
        Reply::new(200, SERVER_WITHOUT_CACHE),
        Reply::new(204, NO_CONTENT),
        Reply::new(404, "gone"),
        Reply::new(200, NO_SERVERS),
        Reply::new(200, ROOT_VOLUME),
        Reply::new(204, NO_CONTENT),
        Reply::new(404, "gone"),
        Reply::new(200, NO_VOLUMES),
        Reply::new(200, NO_VOLUMES),
        Reply::new(200, CACHE_VOLUME),
    ];

    let (result, requests) = cleanup_with(backend_fixture, &ledger, replies).await?;
    let report = result.expect("the restarted detach preserves the cache");

    assert!(
        report
            .removed
            .contains(&ResourceRef::server("srv-1", "zone"))
    );
    assert_eq!(
        report.preserved,
        vec![ResourceRef::instance_volume("vol-cache", "zone")]
    );
    assert_eq!(
        requests
            .iter()
            .filter(|request| request.starts_with("DELETE /instance/v1/zones/zone/servers/"))
            .count(),
        1,
        "the server is deleted once after the cache is detached: {requests:?}"
    );
    Ok(())
}

/// Scenario: a refresh reports the server missing, but presence still finds it.
///
/// Invariant: the teardown restarts from the verified presence read and deletes
/// the server only after its detachment is verified, so a stale 404 cannot make
/// cleanup abandon a live server.
#[rstest]
#[tokio::test]
async fn a_server_still_present_after_a_vanished_read_is_restarted(
    backend_fixture: ScalewayBackend,
) -> Result<()> {
    let ledger = ledger_with(&[(ResourceRef::server("srv-1", "zone"), Disposition::Owned)]);
    let replies = vec![
        Reply::new(200, BARE_SERVER),
        Reply::new(404, "gone"),
        Reply::new(200, BARE_SERVER),
        // The restarted teardown read, the detach read, and its verification.
        Reply::new(200, BARE_SERVER),
        Reply::new(200, BARE_SERVER),
        Reply::new(200, BARE_SERVER),
        Reply::new(204, NO_CONTENT),
        Reply::new(404, "gone"),
        Reply::new(200, NO_SERVERS),
    ];

    let (result, requests) = cleanup_with(backend_fixture, &ledger, replies).await?;
    let report = result.expect("the restarted teardown deletes the present server");

    assert_eq!(report.removed, vec![ResourceRef::server("srv-1", "zone")]);
    assert_eq!(
        requests
            .iter()
            .filter(|request| request.starts_with("DELETE /instance/v1/zones/zone/servers/"))
            .count(),
        1,
        "the server is deleted exactly once after detachment is verified: {requests:?}"
    );
    Ok(())
}

#[rstest]
#[tokio::test]
async fn an_unreadable_presence_check_after_delete_is_residual(
    backend_fixture: ScalewayBackend,
) -> Result<()> {
    let ledger = ledger_with(&[(ResourceRef::server("srv-1", "zone"), Disposition::Owned)]);
    let replies = vec![
        Reply::new(200, BARE_SERVER),
        Reply::new(200, BARE_SERVER),
        // The detach read and its post-patch verification both find nothing
        // without confirmed ownership attached.
        Reply::new(200, BARE_SERVER),
        Reply::new(200, BARE_SERVER),
        Reply::new(204, NO_CONTENT),
        Reply::new(403, "denied"),
    ];

    let result = cleanup_unchecked(backend_fixture, &ledger, replies).await?;
    let failure = result.expect_err("an unreadable check cannot prove absence");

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
async fn an_unreadable_ip_check_is_residual(backend_fixture: ScalewayBackend) -> Result<()> {
    let ledger = ledger_with(&[(
        ResourceRef::public_ip("ip-1", "zone", true),
        Disposition::Owned,
    )]);
    let replies = vec![Reply::new(403, "denied")];

    let result = cleanup_unchecked(backend_fixture, &ledger, replies).await?;
    let failure = result.expect_err("an unreadable address is residue");

    assert!(
        failure
            .residual
            .iter()
            .any(|residual| residual.cause.contains("denied")),
        "{failure:?}"
    );
    Ok(())
}

#[rstest]
#[tokio::test]
async fn a_refused_ip_release_is_residual(backend_fixture: ScalewayBackend) -> Result<()> {
    let ledger = ledger_with(&[(
        ResourceRef::public_ip("ip-1", "zone", true),
        Disposition::Owned,
    )]);
    let replies = vec![
        Reply::new(
            200,
            r#"{"ip":{"id":"ip-1","address":"10.0.0.1","dynamic":true}}"#,
        ),
        Reply::new(500, "release refused"),
    ];

    let result = cleanup_unchecked(backend_fixture, &ledger, replies).await?;
    let failure = result.expect_err("an address that cannot be released is residue");

    assert!(
        failure
            .residual
            .iter()
            .any(|residual| residual.cause.contains("release failed")),
        "{failure:?}"
    );
    Ok(())
}

#[rstest]
#[tokio::test]
async fn an_unreadable_check_after_release_is_residual(
    backend_fixture: ScalewayBackend,
) -> Result<()> {
    let ledger = ledger_with(&[(
        ResourceRef::public_ip("ip-1", "zone", true),
        Disposition::Owned,
    )]);
    let replies = vec![
        Reply::new(
            200,
            r#"{"ip":{"id":"ip-1","address":"10.0.0.1","dynamic":true}}"#,
        ),
        Reply::new(204, NO_CONTENT),
        Reply::new(403, "denied"),
    ];

    let result = cleanup_unchecked(backend_fixture, &ledger, replies).await?;
    let failure = result.expect_err("an unreadable post-release check is residue");

    assert!(
        failure
            .residual
            .iter()
            .any(|residual| residual.cause.contains("denied")),
        "{failure:?}"
    );
    Ok(())
}
