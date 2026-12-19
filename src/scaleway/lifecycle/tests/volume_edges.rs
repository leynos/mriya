//! Edge paths of Block Storage reads and tag reconciliation.
//!
//! A Block Storage volume must leave `in_use` before deletion, and its scope
//! is checked the same way a server's is. Reconciliation treats two matches as
//! ambiguous and a window that closes empty as an unresolved outcome.

use std::time::Duration;

use anyhow::Result;
use rstest::rstest;

use super::{
    backend_fixture,
    http_stub::{Reply, StubApi},
    one_listing_reconcile_window,
};
use crate::{
    ownership::{AllocationScope, AllocationTag, ResourceRef},
    scaleway::{
        ScalewayBackend,
        ScalewayBackendError,
        lifecycle::{ListQuery, models::Presence},
    },
};

/// The block volume while an instance references it.
const BLOCK_IN_USE: &str = concat!(
    r#"{"id":"vol-1","status":"in_use","zone":"zone","#,
    r#""project_id":"proj","tags":[]}"#,
);

/// The allocation tag shared by reconciliation fixtures.
fn tag() -> AllocationTag {
    AllocationTag::parse("mriya-alloc-edge").expect("the fixture tag parses")
}

/// The scope reconciliation fixtures are listed in.
fn scope() -> AllocationScope { AllocationScope::new("zone", "proj") }

/// Points `backend` at a stub scripting `replies` in order.
async fn backend_at(
    mut backend: ScalewayBackend,
    replies: Vec<Reply>,
) -> Result<(ScalewayBackend, StubApi)> {
    let stub = StubApi::start(replies).await?;
    backend.instance_api_base.clone_from(&stub.base_url);
    backend.block_api_base.clone_from(&stub.block_base_url);
    Ok((backend, stub))
}

#[rstest]
#[tokio::test]
async fn a_block_volume_missing_from_the_listing_is_absent(
    backend_fixture: ScalewayBackend,
) -> Result<()> {
    let replies = vec![
        Reply::new(404, "gone"),
        Reply::new(200, r#"{"volumes":[{"id":"other","status":"available"}]}"#),
        Reply::new(200, r#"{"volumes":[]}"#),
    ];
    let (backend, stub) = backend_at(backend_fixture, replies).await?;

    let result = backend
        .block_volume_presence(&ResourceRef::block_volume("vol-1", "zone"), "proj")
        .await;

    assert!(
        matches!(result, Ok(Presence::ConfirmedAbsent)),
        "{result:?}"
    );
    assert_eq!(stub.finish().await?.len(), 3);
    Ok(())
}

#[rstest]
#[tokio::test]
async fn a_listed_block_volume_in_another_project_is_an_error(
    backend_fixture: ScalewayBackend,
) -> Result<()> {
    let replies = vec![
        Reply::new(404, "gone"),
        Reply::new(
            200,
            r#"{"volumes":[{"id":"vol-1","status":"available","zone":"zone","project_id":"other"}]}"#,
        ),
        Reply::new(200, r#"{"volumes":[]}"#),
    ];
    let (backend, stub) = backend_at(backend_fixture, replies).await?;

    let result = backend
        .block_volume_presence(&ResourceRef::block_volume("vol-1", "zone"), "proj")
        .await;

    assert!(
        matches!(
            result,
            Err(ScalewayBackendError::Provider { ref message }) if message.contains("project other")
        ),
        "{result:?}"
    );
    drop(stub);
    Ok(())
}

#[rstest]
#[tokio::test]
async fn a_block_volume_read_of_another_identifier_is_an_error(
    backend_fixture: ScalewayBackend,
) -> Result<()> {
    let (backend, stub) = backend_at(
        backend_fixture,
        vec![Reply::new(
            200,
            r#"{"id":"other","status":"available","zone":"zone","project_id":"proj"}"#,
        )],
    )
    .await?;

    let result = backend
        .block_volume_presence(&ResourceRef::block_volume("vol-1", "zone"), "proj")
        .await;

    assert!(
        matches!(
            result,
            Err(ScalewayBackendError::Provider { ref message }) if message.contains("returned other")
        ),
        "{result:?}"
    );
    drop(stub);
    Ok(())
}

#[rstest]
#[tokio::test]
async fn a_missing_block_volume_needs_no_idle_wait(backend_fixture: ScalewayBackend) -> Result<()> {
    let (backend, stub) = backend_at(backend_fixture, vec![Reply::new(404, "gone")]).await?;

    backend
        .wait_for_block_volume_idle(&ResourceRef::block_volume("vol-1", "zone"))
        .await
        .expect("a volume that disappeared needs no wait");

    assert_eq!(stub.finish().await?.len(), 1);
    Ok(())
}

#[rstest]
#[tokio::test]
async fn a_block_volume_that_stays_in_use_times_out(
    mut backend_fixture: ScalewayBackend,
) -> Result<()> {
    backend_fixture.wait_timeout = Duration::ZERO;
    let (backend, stub) = backend_at(backend_fixture, vec![Reply::new(200, BLOCK_IN_USE)]).await?;

    let result = backend
        .wait_for_block_volume_idle(&ResourceRef::block_volume("vol-1", "zone"))
        .await;

    assert!(
        matches!(result, Err(ScalewayBackendError::VolumeTimeout { .. })),
        "{result:?}"
    );
    drop(stub);
    Ok(())
}

#[rstest]
#[tokio::test]
async fn a_block_volume_listing_sends_the_tag_filter(
    backend_fixture: ScalewayBackend,
) -> Result<()> {
    let replies = vec![
        Reply::new(
            200,
            concat!(
                r#"{"volumes":[{"id":"match","status":"available","zone":"zone","#,
                r#""project_id":"proj","tags":["wanted"]}]}"#,
            ),
        ),
        Reply::new(200, r#"{"volumes":[]}"#),
    ];
    let (backend, stub) = backend_at(backend_fixture, replies).await?;

    let volumes = backend
        .list_block_volumes(ListQuery {
            zone: "zone",
            project_id: "proj",
            tag: Some("wanted"),
        })
        .await
        .expect("the listing succeeds");

    assert_eq!(
        volumes
            .iter()
            .map(|volume| volume.id.as_str())
            .collect::<Vec<_>>(),
        vec!["match"]
    );
    let requests = stub.finish().await?;
    assert!(
        requests
            .first()
            .is_some_and(|request| request.contains("tags=wanted")),
        "{requests:?}"
    );
    Ok(())
}

#[rstest]
#[tokio::test]
async fn find_server_by_tag_returns_none_for_an_empty_listing(
    backend_fixture: ScalewayBackend,
) -> Result<()> {
    let (backend, stub) =
        backend_at(backend_fixture, vec![Reply::new(200, r#"{"servers":[]}"#)]).await?;

    let found = backend.find_server_by_tag(&tag(), &scope()).await?;

    assert!(found.is_none(), "the lookup must resolve nothing");
    assert_eq!(stub.finish().await?.len(), 1);
    Ok(())
}

#[rstest]
#[tokio::test]
async fn find_server_by_tag_ignores_a_server_without_the_tag(
    backend_fixture: ScalewayBackend,
) -> Result<()> {
    let replies = vec![
        Reply::new(
            200,
            r#"{"servers":[{"id":"srv-1","zone":"zone","project":"proj","tags":["other"]}]}"#,
        ),
        Reply::new(200, r#"{"servers":[]}"#),
    ];
    let (backend, stub) = backend_at(backend_fixture, replies).await?;

    let found = backend.find_server_by_tag(&tag(), &scope()).await?;

    assert!(found.is_none(), "the lookup must resolve nothing");
    assert_eq!(stub.finish().await?.len(), 2);
    Ok(())
}

#[rstest]
#[tokio::test]
async fn reconcile_server_rejects_two_matches(mut backend_fixture: ScalewayBackend) -> Result<()> {
    backend_fixture.wait_timeout = Duration::from_secs(5);
    let page = concat!(
        r#"{"servers":["#,
        r#"{"id":"srv-1","zone":"zone","project":"proj","tags":["mriya-alloc-edge"]},"#,
        r#"{"id":"srv-2","zone":"zone","project":"proj","tags":["mriya-alloc-edge"]}]}"#,
    );
    let replies = vec![Reply::new(200, page), Reply::new(200, r#"{"servers":[]}"#)];
    let (backend, stub) = backend_at(backend_fixture, replies).await?;

    let result = backend.reconcile_server(&tag(), &scope()).await;

    assert!(
        matches!(result, Err(ScalewayBackendError::AmbiguousOutcome { .. })),
        "{result:?}"
    );
    drop(stub);
    Ok(())
}

/// A zero-length window starts no listing at all.
///
/// The stub scripts no replies, so a listing would fail to connect; returning
/// `None` and consuming nothing proves the deadline was checked first.
#[rstest]
#[tokio::test]
async fn reconcile_server_returns_none_after_the_window(
    mut backend_fixture: ScalewayBackend,
) -> Result<()> {
    backend_fixture.wait_timeout = Duration::ZERO;
    let (backend, stub) = backend_at(backend_fixture, Vec::new()).await?;

    let found = backend.reconcile_server(&tag(), &scope()).await?;

    assert!(found.is_none(), "the lookup must resolve nothing");
    assert_eq!(
        stub.finish().await?.len(),
        0,
        "a listing must not start after the window closed"
    );
    Ok(())
}

/// A listing that starts inside the window is not followed by another once the
/// window closes while it sleeps.
#[rstest]
#[tokio::test]
async fn reconcile_server_does_not_start_a_second_listing_after_expiry(
    mut backend_fixture: ScalewayBackend,
) -> Result<()> {
    one_listing_reconcile_window(&mut backend_fixture);
    let (backend, stub) =
        backend_at(backend_fixture, vec![Reply::new(200, r#"{"servers":[]}"#)]).await?;

    let found = backend.reconcile_server(&tag(), &scope()).await?;

    assert!(found.is_none(), "the lookup must resolve nothing");
    assert_eq!(
        stub.finish().await?.len(),
        1,
        "the sleep must be capped at the remaining budget"
    );
    Ok(())
}

#[rstest]
#[tokio::test]
async fn reconcile_volume_rejects_two_matches(mut backend_fixture: ScalewayBackend) -> Result<()> {
    backend_fixture.wait_timeout = Duration::from_secs(5);
    let replies = vec![
        Reply::new(
            200,
            concat!(
                r#"{"volumes":["#,
                r#"{"id":"vol-1","volume_type":"l_ssd","zone":"zone","tags":["mriya-alloc-edge"]},"#,
                r#"{"id":"vol-2","volume_type":"l_ssd","zone":"zone","tags":["mriya-alloc-edge"]}]}"#,
            ),
        ),
        Reply::new(200, r#"{"volumes":[]}"#),
        Reply::new(200, r#"{"volumes":[]}"#),
    ];
    let (backend, stub) = backend_at(backend_fixture, replies).await?;

    let result = backend.reconcile_volume(&tag(), &scope()).await;

    assert!(
        matches!(result, Err(ScalewayBackendError::AmbiguousOutcome { .. })),
        "{result:?}"
    );
    drop(stub);
    Ok(())
}

/// A zero-length window starts no listing at all.
///
/// The stub scripts no replies, so a listing would fail to connect; returning
/// `None` and consuming nothing proves the deadline was checked first.
#[rstest]
#[tokio::test]
async fn reconcile_volume_returns_none_after_the_window(
    mut backend_fixture: ScalewayBackend,
) -> Result<()> {
    backend_fixture.wait_timeout = Duration::ZERO;
    let (backend, stub) = backend_at(backend_fixture, Vec::new()).await?;

    let found = backend.reconcile_volume(&tag(), &scope()).await?;

    assert!(found.is_none(), "the lookup must resolve nothing");
    assert_eq!(
        stub.finish().await?.len(),
        0,
        "a listing must not start after the window closed"
    );
    Ok(())
}

/// A listing that starts inside the window is not followed by another once the
/// window closes while it sleeps.
#[rstest]
#[tokio::test]
async fn reconcile_volume_does_not_start_a_second_listing_after_expiry(
    mut backend_fixture: ScalewayBackend,
) -> Result<()> {
    one_listing_reconcile_window(&mut backend_fixture);
    // One reconciliation cycle lists both provider volume types.
    let replies = vec![
        Reply::new(200, r#"{"volumes":[]}"#),
        Reply::new(200, r#"{"volumes":[]}"#),
    ];
    let (backend, stub) = backend_at(backend_fixture, replies).await?;

    let found = backend.reconcile_volume(&tag(), &scope()).await?;

    assert!(found.is_none(), "the lookup must resolve nothing");
    assert_eq!(
        stub.finish().await?.len(),
        2,
        "both volume-type listings belong to one cycle; no second cycle may start"
    );
    Ok(())
}
