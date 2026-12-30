//! Block Storage read and idle-wait edges.
//!
//! A Block Storage volume must leave `in_use` before deletion, its scope is
//! checked the same way a server's is, and an expired deadline starts no read.

use std::time::Duration;

use anyhow::Result;
use rstest::rstest;

use super::{backend_fixture, http_stub::Reply, volume_edges::backend_at};
use crate::{
    ownership::ResourceRef,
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
    backend_fixture.wait_timeout = Duration::from_millis(10);
    backend_fixture.poll_interval = Duration::from_secs(3_600);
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

/// A polling loop whose absolute teardown deadline has already passed starts
/// no provider read at all; the deadline is checked at the loop head.
#[rstest]
#[tokio::test]
async fn an_expired_absolute_deadline_starts_no_block_volume_read(
    mut backend_fixture: ScalewayBackend,
) -> Result<()> {
    backend_fixture.wait_timeout = Duration::from_secs(5);
    backend_fixture.absolute_wait_deadline = Some(tokio::time::Instant::now());
    let (backend, stub) = backend_at(backend_fixture, vec![Reply::new(200, BLOCK_IN_USE)]).await?;

    let result = backend
        .wait_for_block_volume_idle(&ResourceRef::block_volume("vol-1", "zone"))
        .await;

    assert!(
        matches!(result, Err(ScalewayBackendError::VolumeTimeout { .. })),
        "{result:?}"
    );
    let requests = stub.requests();
    assert!(
        requests.is_empty(),
        "no read may start once the deadline has passed: {requests:?}"
    );
    stub.shutdown().await;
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
