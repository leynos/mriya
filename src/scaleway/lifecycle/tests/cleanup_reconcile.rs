//! Reconciliation of interrupted creates during cleanup.
//!
//! A create whose response was lost leaves a tag in the journal and no
//! identifier. Cleanup must rediscover the resource by tag before it can
//! delete it, and must not settle the journal when the lookup is ambiguous or
//! finds nothing.

use std::time::Duration;

use anyhow::Result;
use rstest::rstest;

use super::{
    backend_fixture,
    cleanup_flow::{
        NO_SERVERS,
        NO_VOLUMES,
        ROOT_VOLUME,
        cleanup_unchecked,
        cleanup_with,
        ledger_with,
    },
    http_stub::{Reply, StubApi},
};
use crate::{
    ownership::{Disposition, PendingCreate, ResourceLedger, ResourceRef},
    scaleway::{ScalewayBackend, ScalewayBackendError},
};

/// A ledger with an unknown allocation outcome and no recorded identifier.
fn unresolved_ledger() -> ResourceLedger {
    let ledger = ResourceLedger::in_memory(crate::ownership::AllocationScope::new("zone", "proj"));
    ledger.mark_outcome_unknown();
    ledger
}

/// A server object carrying `tag` and its root volume.
fn server_object(tag: &str) -> String {
    format!(
        concat!(
            r#"{{"id":"srv-1","zone":"zone","project":"proj","state":"stopped","#,
            r#""tags":["{tag}"],"allowed_actions":[],"volumes":{{"#,
            r#""0":{{"id":"vol-root","volume_type":"l_ssd","zone":"zone"}}}}}}"#,
        ),
        tag = tag
    )
}

/// The single-server response wrapper the presence read expects.
fn server_response(tag: &str) -> String { format!(r#"{{"server":{}}}"#, server_object(tag)) }

/// A volume object carrying `tag`.
fn volume_object(tag: &str) -> String {
    format!(r#"{{"id":"vol-root","volume_type":"l_ssd","zone":"zone","tags":["{tag}"]}}"#)
}

#[rstest]
#[tokio::test]
async fn an_unresolved_server_is_found_by_tag_and_cleaned(
    backend_fixture: ScalewayBackend,
) -> Result<()> {
    let ledger = unresolved_ledger();
    let tag = ledger.tag();
    let replies = vec![
        Reply::new(
            200,
            format!(r#"{{"servers":[{}]}}"#, server_object(tag.as_str())),
        ),
        Reply::new(200, NO_SERVERS),
        Reply::new(200, server_response(tag.as_str())),
        Reply::new(200, server_response(tag.as_str())),
        // The detach read and its post-patch verification.
        Reply::new(200, server_response(tag.as_str())),
        Reply::new(200, server_response(tag.as_str())),
        Reply::new(204, ""),
        Reply::new(404, "gone"),
        Reply::new(200, NO_SERVERS),
        Reply::new(200, ROOT_VOLUME),
        Reply::new(204, ""),
        Reply::new(404, "gone"),
        Reply::new(200, NO_VOLUMES),
        Reply::new(200, NO_VOLUMES),
    ];

    let (result, _requests) = cleanup_with(backend_fixture, &ledger, replies).await?;
    let report = result.expect("the reconciled server and its root are removed");

    assert!(
        report
            .removed
            .contains(&ResourceRef::server("srv-1", "zone"))
    );
    assert!(
        report
            .removed
            .contains(&ResourceRef::instance_volume("vol-root", "zone"))
    );
    Ok(())
}

#[rstest]
#[tokio::test]
async fn a_pending_server_with_no_tag_match_is_unresolved(
    mut backend_fixture: ScalewayBackend,
) -> Result<()> {
    backend_fixture.wait_timeout = Duration::ZERO;
    let ledger = ResourceLedger::in_memory(crate::ownership::AllocationScope::new("zone", "proj"));
    ledger
        .mark_pending_create(PendingCreate::Server)
        .expect("the in-memory journal records the marker");

    let result =
        cleanup_unchecked(backend_fixture, &ledger, vec![Reply::new(200, NO_SERVERS)]).await?;
    let failure = result.expect_err("an unresolved create is residue");

    assert!(
        failure
            .causes
            .iter()
            .any(|cause| cause.contains("server create outcome unresolved")),
        "{failure:?}"
    );
    Ok(())
}

#[rstest]
#[tokio::test]
async fn a_pending_volume_with_no_tag_match_is_unresolved(
    mut backend_fixture: ScalewayBackend,
) -> Result<()> {
    backend_fixture.wait_timeout = Duration::ZERO;
    let ledger = ResourceLedger::in_memory(crate::ownership::AllocationScope::new("zone", "proj"));
    ledger
        .mark_pending_create(PendingCreate::Volume)
        .expect("the in-memory journal records the marker");

    let result = cleanup_unchecked(
        backend_fixture,
        &ledger,
        vec![Reply::new(200, NO_VOLUMES), Reply::new(200, NO_VOLUMES)],
    )
    .await?;
    let failure = result.expect_err("an unresolved volume create is residue");

    assert!(
        failure
            .causes
            .iter()
            .any(|cause| cause.contains("allocation outcome unknown")),
        "{failure:?}"
    );
    Ok(())
}

#[rstest]
#[tokio::test]
async fn a_pending_volume_found_by_tag_is_recorded_and_deleted(
    backend_fixture: ScalewayBackend,
) -> Result<()> {
    let ledger = ResourceLedger::in_memory(crate::ownership::AllocationScope::new("zone", "proj"));
    ledger
        .mark_pending_create(PendingCreate::Volume)
        .expect("the in-memory journal records the marker");
    let tag = ledger.tag();
    let replies = vec![
        Reply::new(
            200,
            format!(r#"{{"volumes":[{}]}}"#, volume_object(tag.as_str())),
        ),
        Reply::new(200, NO_VOLUMES),
        Reply::new(200, NO_VOLUMES),
        Reply::new(200, ROOT_VOLUME),
        Reply::new(204, ""),
        Reply::new(404, "gone"),
        Reply::new(200, NO_VOLUMES),
        Reply::new(200, NO_VOLUMES),
    ];

    let result = cleanup_unchecked(backend_fixture, &ledger, replies).await?;
    let report = result.expect("the reconciled volume is deleted and verified gone");

    assert_eq!(
        report.removed,
        vec![ResourceRef::instance_volume("vol-root", "zone")]
    );
    Ok(())
}

#[rstest]
#[tokio::test]
async fn a_recorded_server_settles_its_pending_marker(
    backend_fixture: ScalewayBackend,
) -> Result<()> {
    let ledger = ledger_with(&[(ResourceRef::server("srv-1", "zone"), Disposition::Owned)]);
    ledger
        .mark_pending_create(PendingCreate::Server)
        .expect("the in-memory journal records the marker");
    let replies = vec![Reply::new(404, "gone"), Reply::new(200, NO_SERVERS)];

    let (result, _requests) = cleanup_with(backend_fixture, &ledger, replies).await?;
    result.expect("the absent server is removed");

    assert_eq!(
        ledger.pending_create(),
        None,
        "a recorded server settles the in-flight marker"
    );
    Ok(())
}

#[rstest]
#[tokio::test]
async fn find_server_by_tag_returns_the_only_match(backend_fixture: ScalewayBackend) -> Result<()> {
    let ledger = unresolved_ledger();
    let tag = ledger.tag();
    let scope = ledger.scope();
    let mut backend = backend_fixture;
    let stub = StubApi::start(vec![
        Reply::new(
            200,
            format!(r#"{{"servers":[{}]}}"#, server_object(tag.as_str())),
        ),
        Reply::new(200, NO_SERVERS),
    ])
    .await?;
    backend.instance_api_base.clone_from(&stub.base_url);

    let found = backend.find_server_by_tag(&tag, &scope).await?;

    assert_eq!(
        found.as_ref().map(|server| server.id.as_str()),
        Some("srv-1")
    );
    let requests = stub.finish().await?;
    assert_eq!(requests.len(), 2);
    Ok(())
}

#[rstest]
#[tokio::test]
async fn find_server_by_tag_rejects_more_than_one_match(
    backend_fixture: ScalewayBackend,
) -> Result<()> {
    let ledger = unresolved_ledger();
    let tag = ledger.tag();
    let scope = ledger.scope();
    let mut backend = backend_fixture;
    let other = server_object(tag.as_str()).replace("srv-1", "srv-2");
    let page = format!(
        r#"{{"servers":[{},{}]}}"#,
        server_object(tag.as_str()),
        other
    );
    let stub = StubApi::start(vec![Reply::new(200, page), Reply::new(200, NO_SERVERS)]).await?;
    backend.instance_api_base.clone_from(&stub.base_url);

    let result = backend.find_server_by_tag(&tag, &scope).await;

    assert!(
        matches!(result, Err(ScalewayBackendError::AmbiguousOutcome { .. })),
        "{result:?}"
    );
    drop(stub);
    Ok(())
}

#[rstest]
#[tokio::test]
async fn find_server_by_tag_reports_a_listing_failure(
    backend_fixture: ScalewayBackend,
) -> Result<()> {
    let ledger = unresolved_ledger();
    let tag = ledger.tag();
    let scope = ledger.scope();
    let mut backend = backend_fixture;
    let stub = StubApi::start(vec![Reply::new(403, "denied")]).await?;
    backend.instance_api_base.clone_from(&stub.base_url);

    let result = backend.find_server_by_tag(&tag, &scope).await;

    assert!(
        matches!(result, Err(ScalewayBackendError::AccessDenied { .. })),
        "{result:?}"
    );
    drop(stub);
    Ok(())
}
