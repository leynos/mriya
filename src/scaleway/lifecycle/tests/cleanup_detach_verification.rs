//! Detachment against the latest read, with identity and attachment checks.
//!
//! A volume attached after cleanup's refresh must still be detached, because
//! the PATCH replaces the whole map; a volume that remains attached after the
//! PATCH (or appears in its verification read) must keep the server and be
//! reported. The teardown reads also refuse an omitted attachment map and a
//! server whose identity contradicts the record.

use anyhow::Result;
use rstest::rstest;

use super::{
    backend_fixture,
    cleanup_flow::{
        NO_SERVERS,
        NO_VOLUMES,
        ROOT_VOLUME,
        SERVER_WITHOUT_CACHE,
        cleanup_unchecked,
        cleanup_with,
        ledger_with,
    },
    http_stub::{Reply, request_body},
};
use crate::{
    ownership::{Disposition, ResourceRef},
    scaleway::ScalewayBackend,
};

/// The server with a second, unrecorded volume attached after the refresh.
const SERVER_WITH_UNRECORDED: &str = concat!(
    r#"{"server":{"id":"srv-1","zone":"zone","project":"proj","state":"stopped","#,
    r#""tags":[],"allowed_actions":[],"volumes":{"#,
    r#""0":{"id":"vol-root","volume_type":"l_ssd","zone":"zone"},"#,
    r#""1":{"id":"vol-user","volume_type":"l_ssd","zone":"zone"}}}}"#,
);

/// A server that reports an explicit empty attachment map.
const SERVER_WITH_NO_ATTACHMENTS: &str = concat!(
    r#"{"server":{"id":"srv-1","zone":"zone","project":"proj","state":"stopped","#,
    r#""tags":[],"allowed_actions":[],"volumes":{}}}"#,
);

/// A server whose response omits the attachment map entirely.
const SERVER_WITHOUT_MAP: &str = concat!(
    r#"{"server":{"id":"srv-1","zone":"zone","project":"proj","state":"stopped","#,
    r#""tags":[],"allowed_actions":[]}}"#,
);

/// A server read that names a different identifier.
const OTHER_SERVER: &str = concat!(
    r#"{"server":{"id":"other","zone":"zone","project":"proj","state":"stopped","#,
    r#""tags":[],"allowed_actions":[],"volumes":{}}}"#,
);

/// A ledger owning the server and its root volume.
fn server_ledger() -> crate::ownership::ResourceLedger {
    ledger_with(&[
        (ResourceRef::server("srv-1", "zone"), Disposition::Owned),
        (
            ResourceRef::instance_volume("vol-root", "zone"),
            Disposition::Owned,
        ),
    ])
}

/// Scenario: a volume attaches after cleanup's refresh read.
///
/// Invariant: the detach's own latest read classifies the unrecorded volume as
/// preserved, the PATCH removes it, and the server is still not deleted until
/// the fresh read confirms it is gone.
#[rstest]
#[tokio::test]
async fn a_late_attachment_is_detached_from_the_latest_read(
    backend_fixture: ScalewayBackend,
) -> Result<()> {
    let ledger = server_ledger();
    let replies = vec![
        Reply::new(200, SERVER_WITHOUT_CACHE),
        Reply::new(200, SERVER_WITHOUT_CACHE),
        // The detach's own read sees the late attachment.
        Reply::new(200, SERVER_WITH_UNRECORDED),
        Reply::new(200, "{}"),
        // The PATCH removed it, so verification is empty of unowned volumes.
        Reply::new(200, SERVER_WITHOUT_CACHE),
        Reply::new(204, ""),
        Reply::new(404, "gone"),
        Reply::new(200, NO_SERVERS),
        Reply::new(200, ROOT_VOLUME),
        Reply::new(204, ""),
        Reply::new(404, "gone"),
        Reply::new(200, NO_VOLUMES),
        Reply::new(200, NO_VOLUMES),
    ];

    let (result, requests) = cleanup_with(backend_fixture, &ledger, replies).await?;
    let report = result.expect("the late attachment is detached before deletion");

    assert!(
        report
            .removed
            .contains(&ResourceRef::server("srv-1", "zone"))
    );
    let patch = requests
        .iter()
        .find(|request| request.starts_with("PATCH "))
        .ok_or_else(|| anyhow::anyhow!("the detach patch must be sent"))?;
    let body = request_body(patch)?;
    assert_eq!(
        body.pointer("/volumes/0/id")
            .and_then(serde_json::Value::as_str),
        Some("vol-root"),
        "{body}"
    );
    assert!(
        body.pointer("/volumes/1").is_none(),
        "the late attachment must not be kept: {body}"
    );
    Ok(())
}

/// Scenario: a non-owned volume still reports attached after the PATCH.
///
/// Invariant: cleanup refuses to report success, keeps the server, and names
/// the lingering volume, so deleting the server cannot destroy it.
#[rstest]
#[tokio::test]
async fn a_volume_still_attached_after_the_patch_keeps_the_server(
    backend_fixture: ScalewayBackend,
) -> Result<()> {
    let ledger = server_ledger();
    let replies = vec![
        Reply::new(200, SERVER_WITHOUT_CACHE),
        Reply::new(200, SERVER_WITHOUT_CACHE),
        Reply::new(200, SERVER_WITH_UNRECORDED),
        Reply::new(200, "{}"),
        // The fresh read still reports the volume without confirmed ownership.
        Reply::new(200, SERVER_WITH_UNRECORDED),
        // The owned root is still deleted afterwards.
        Reply::new(200, ROOT_VOLUME),
        Reply::new(204, ""),
        Reply::new(404, "gone"),
        Reply::new(200, NO_VOLUMES),
        Reply::new(200, NO_VOLUMES),
    ];

    let (result, requests) = cleanup_with(backend_fixture, &ledger, replies).await?;
    let failure = result.expect_err("a lingering volume must keep the server");

    assert!(
        failure
            .residual
            .iter()
            .any(|residual| residual.cause.contains("vol-user")),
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

/// Scenario: the provider reports an explicit empty attachment map.
///
/// Invariant: the empty map is valid, so cleanup verifies detachment and
/// deletes the server.
#[rstest]
#[tokio::test]
async fn an_explicit_empty_attachment_map_confirms_detachment(
    backend_fixture: ScalewayBackend,
) -> Result<()> {
    let ledger = ledger_with(&[(ResourceRef::server("srv-1", "zone"), Disposition::Owned)]);
    let replies = vec![
        Reply::new(200, SERVER_WITH_NO_ATTACHMENTS),
        Reply::new(200, SERVER_WITH_NO_ATTACHMENTS),
        Reply::new(200, SERVER_WITH_NO_ATTACHMENTS),
        Reply::new(200, SERVER_WITH_NO_ATTACHMENTS),
        Reply::new(204, ""),
        Reply::new(404, "gone"),
        Reply::new(200, NO_SERVERS),
    ];

    let result = cleanup_unchecked(backend_fixture, &ledger, replies).await?;
    let report = result.expect("an empty map proves nothing is attached");

    assert!(
        report
            .removed
            .contains(&ResourceRef::server("srv-1", "zone"))
    );
    Ok(())
}

/// Scenario: a teardown read omits the attachment map.
///
/// Invariant: cleanup refuses to treat the server as detached and leaves it
/// undeleted rather than risk taking a preserved volume with it.
#[rstest]
#[tokio::test]
async fn an_omitted_attachment_map_fails_the_teardown_read(
    backend_fixture: ScalewayBackend,
) -> Result<()> {
    let ledger = ledger_with(&[(ResourceRef::server("srv-1", "zone"), Disposition::Owned)]);
    let replies = vec![
        Reply::new(200, SERVER_WITHOUT_MAP),
        Reply::new(200, SERVER_WITHOUT_MAP),
    ];

    let (result, requests) = cleanup_with(backend_fixture, &ledger, replies).await?;
    let failure = result.expect_err("an omitted map cannot prove detachment");

    assert!(
        failure
            .residual
            .iter()
            .any(|residual| residual.cause.contains("omitted the attached-volume map")),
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

/// Scenario: the detach's first read names another server.
///
/// Invariant: the identity check fails before the volume map is used, so no
/// PATCH reaches the wrong server.
#[rstest]
#[tokio::test]
async fn a_mismatched_detach_read_is_rejected_before_the_patch(
    backend_fixture: ScalewayBackend,
) -> Result<()> {
    let ledger = server_ledger();
    let replies = vec![
        Reply::new(200, SERVER_WITHOUT_CACHE),
        Reply::new(200, SERVER_WITHOUT_CACHE),
        Reply::new(200, OTHER_SERVER),
        // The owned root is still deleted afterwards.
        Reply::new(200, ROOT_VOLUME),
        Reply::new(204, ""),
        Reply::new(404, "gone"),
        Reply::new(200, NO_VOLUMES),
        Reply::new(200, NO_VOLUMES),
    ];

    let (result, requests) = cleanup_with(backend_fixture, &ledger, replies).await?;
    let failure = result.expect_err("a mismatched detach read is residue");

    assert!(
        failure
            .residual
            .iter()
            .any(|residual| residual.cause.contains("returned other")),
        "{failure:?}"
    );
    assert!(
        !requests.iter().any(|request| request.starts_with("PATCH ")),
        "no volume map may be sent to another server: {requests:?}"
    );
    assert!(
        !requests
            .iter()
            .any(|request| request.starts_with("DELETE /instance/v1/zones/zone/servers/")),
        "the server must not be deleted: {requests:?}"
    );
    Ok(())
}

/// Scenario: the post-patch verification read names another server.
///
/// Invariant: the identity check rejects the response before it can confirm
/// detachment, so cleanup keeps the server and reports the mismatch.
#[rstest]
#[tokio::test]
async fn a_mismatched_verification_read_cannot_confirm_detachment(
    backend_fixture: ScalewayBackend,
) -> Result<()> {
    let ledger = server_ledger();
    let replies = vec![
        Reply::new(200, SERVER_WITHOUT_CACHE),
        Reply::new(200, SERVER_WITHOUT_CACHE),
        Reply::new(200, SERVER_WITHOUT_CACHE),
        Reply::new(200, OTHER_SERVER),
        // The owned root is still deleted afterwards.
        Reply::new(200, ROOT_VOLUME),
        Reply::new(204, ""),
        Reply::new(404, "gone"),
        Reply::new(200, NO_VOLUMES),
        Reply::new(200, NO_VOLUMES),
    ];

    let (result, requests) = cleanup_with(backend_fixture, &ledger, replies).await?;
    let failure = result.expect_err("a mismatched verification read is residue");

    assert!(
        failure
            .residual
            .iter()
            .any(|residual| residual.cause.contains("returned other")),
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
