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
        cleanup_unchecked,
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
async fn a_server_that_vanishes_before_the_refresh_is_deleted_and_verified(
    backend_fixture: ScalewayBackend,
) -> Result<()> {
    let ledger = ledger_with(&[(ResourceRef::server("srv-1", "zone"), Disposition::Owned)]);
    let replies = vec![
        Reply::new(200, BARE_SERVER),
        Reply::new(404, "gone"),
        Reply::new(204, NO_CONTENT),
        Reply::new(404, "gone"),
        Reply::new(200, NO_SERVERS),
    ];

    let result = cleanup_unchecked(backend_fixture, &ledger, replies).await?;
    let report = result.expect("the vanished server is deleted and verified absent");

    assert_eq!(report.removed, vec![ResourceRef::server("srv-1", "zone")]);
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
    let replies = vec![
        Reply::new(200, SERVER_WITH_CACHE),
        Reply::new(200, SERVER_WITH_CACHE),
        // The detach's own read finds the server gone, so no PATCH is sent.
        Reply::new(404, "gone"),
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

    let result = cleanup_unchecked(backend_fixture, &ledger, replies).await?;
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
        Reply::new(200, r#"{"ip":{"id":"ip-1","address":"10.0.0.1"}}"#),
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
        Reply::new(200, r#"{"ip":{"id":"ip-1","address":"10.0.0.1"}}"#),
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
