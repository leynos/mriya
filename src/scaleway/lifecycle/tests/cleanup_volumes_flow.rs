//! Cleanup of owned and preserved volumes through a loopback Scaleway API.
//!
//! Block Storage volumes must leave `in_use` before deletion, while Instances
//! API volumes are deleted directly once the server is gone. A preserved
//! volume is never deleted: cleanup verifies it exists and is detached.

use anyhow::Result;
use rstest::rstest;

use super::{
    backend_fixture,
    cleanup_flow::{CACHE_VOLUME, NO_CONTENT, cleanup_unchecked, cleanup_with, ledger_with},
    http_stub::Reply,
    short_wait_backend,
};
use crate::{
    ownership::{Disposition, ResourceRef},
    scaleway::ScalewayBackend,
};

/// A Block Storage volume the provider reports as available.
const BLOCK_AVAILABLE: &str = concat!(
    r#"{"id":"vol-block","status":"available","zone":"zone","#,
    r#""project_id":"proj","tags":[]}"#,
);

/// The same volume while an instance still references it.
const BLOCK_IN_USE: &str = concat!(
    r#"{"id":"vol-block","status":"in_use","zone":"zone","#,
    r#""project_id":"proj","tags":[]}"#,
);

/// An empty page for the Block Storage volume listing.
const NO_BLOCK_VOLUMES: &str = r#"{"volumes":[]}"#;

#[rstest]
#[tokio::test]
async fn an_owned_block_volume_is_deleted_after_leaving_use(
    backend_fixture: ScalewayBackend,
) -> Result<()> {
    let ledger = ledger_with(&[(
        ResourceRef::block_volume("vol-block", "zone"),
        Disposition::Owned,
    )]);
    let replies = vec![
        Reply::new(200, BLOCK_AVAILABLE),
        Reply::new(200, BLOCK_AVAILABLE),
        Reply::new(204, NO_CONTENT),
        Reply::new(404, "gone"),
        Reply::new(200, NO_BLOCK_VOLUMES),
    ];

    let (result, requests) = cleanup_with(backend_fixture, &ledger, replies).await?;
    let report = result.expect("an idle block volume is deleted and verified gone");

    assert_eq!(
        report.removed,
        vec![ResourceRef::block_volume("vol-block", "zone")]
    );
    assert!(
        requests.get(2).is_some_and(
            |request| request.starts_with("DELETE /block/v1/zones/zone/volumes/vol-block")
        ),
        "{requests:?}"
    );
    Ok(())
}

#[rstest]
#[tokio::test]
async fn an_owned_block_volume_waits_for_in_use_to_clear(
    backend_fixture: ScalewayBackend,
) -> Result<()> {
    let ledger = ledger_with(&[(
        ResourceRef::block_volume("vol-block", "zone"),
        Disposition::Owned,
    )]);
    let replies = vec![
        Reply::new(200, BLOCK_IN_USE),
        Reply::new(200, BLOCK_AVAILABLE),
        Reply::new(204, NO_CONTENT),
        Reply::new(404, "gone"),
        Reply::new(200, NO_BLOCK_VOLUMES),
    ];

    let (result, _requests) = cleanup_with(backend_fixture, &ledger, replies).await?;
    let report = result.expect("a volume that leaves in_use is deleted");

    assert_eq!(
        report.removed,
        vec![ResourceRef::block_volume("vol-block", "zone")]
    );
    Ok(())
}

#[rstest]
#[tokio::test]
async fn a_block_volume_that_stays_in_use_is_reported(
    mut short_wait_backend: ScalewayBackend,
) -> Result<()> {
    short_wait_backend.wait_timeout = std::time::Duration::ZERO;
    let ledger = ledger_with(&[(
        ResourceRef::block_volume("vol-block", "zone"),
        Disposition::Owned,
    )]);
    let replies = (0..8)
        .map(|_| Reply::new(200, BLOCK_IN_USE))
        .collect::<Vec<_>>();

    let result = cleanup_unchecked(short_wait_backend, &ledger, replies).await?;
    let failure = result.expect_err("a volume stuck in use cannot be verified gone");

    assert!(
        failure
            .residual
            .iter()
            .any(|residual| residual.cause.contains("in_use")),
        "{failure:?}"
    );
    Ok(())
}

#[rstest]
#[tokio::test]
async fn a_preserved_volume_still_attached_is_reported(
    backend_fixture: ScalewayBackend,
) -> Result<()> {
    let ledger = ledger_with(&[(
        ResourceRef::instance_volume("vol-cache", "zone"),
        Disposition::Retained,
    )]);
    let replies = vec![Reply::new(
        200,
        r#"{"volume":{"id":"vol-cache","zone":"zone","server":{"id":"srv-1"}}}"#,
    )];

    let (result, _requests) = cleanup_with(backend_fixture, &ledger, replies).await?;
    let failure = result.expect_err("an attached cache is not a preserved volume");

    assert!(
        failure
            .residual
            .iter()
            .any(|residual| residual.cause.contains("still attached to server srv-1")),
        "{failure:?}"
    );
    Ok(())
}

#[rstest]
#[tokio::test]
async fn a_preserved_volume_missing_from_the_provider_is_reported(
    backend_fixture: ScalewayBackend,
) -> Result<()> {
    let ledger = ledger_with(&[(
        ResourceRef::instance_volume("vol-cache", "zone"),
        Disposition::Retained,
    )]);
    let replies = vec![
        Reply::new(404, "gone"),
        Reply::new(200, r#"{"volumes":[]}"#),
        Reply::new(200, r#"{"volumes":[]}"#),
    ];

    let (result, _requests) = cleanup_with(backend_fixture, &ledger, replies).await?;
    let failure = result.expect_err("a missing preserved volume is residual");

    assert!(
        failure
            .residual
            .iter()
            .any(|residual| residual.cause.contains("preserved volume is missing")),
        "{failure:?}"
    );
    Ok(())
}

#[rstest]
#[tokio::test]
async fn a_preserved_block_volume_in_use_is_reported(
    backend_fixture: ScalewayBackend,
) -> Result<()> {
    let ledger = ledger_with(&[(
        ResourceRef::block_volume("vol-block", "zone"),
        Disposition::Borrowed,
    )]);
    let replies = vec![Reply::new(200, BLOCK_IN_USE)];

    let (result, _requests) = cleanup_with(backend_fixture, &ledger, replies).await?;
    let failure = result.expect_err("a borrowed volume must survive detached");

    assert!(
        failure
            .residual
            .iter()
            .any(|residual| residual.cause.contains("an instance")),
        "{failure:?}"
    );
    Ok(())
}

#[rstest]
#[tokio::test]
async fn a_detached_preserved_volume_is_reported_preserved(
    backend_fixture: ScalewayBackend,
) -> Result<()> {
    let ledger = ledger_with(&[(
        ResourceRef::instance_volume("vol-cache", "zone"),
        Disposition::Retained,
    )]);
    let replies = vec![Reply::new(200, CACHE_VOLUME)];

    let (result, _requests) = cleanup_with(backend_fixture, &ledger, replies).await?;
    let report = result.expect("a detached cache volume is preserved");

    assert_eq!(
        report.preserved,
        vec![ResourceRef::instance_volume("vol-cache", "zone")]
    );
    assert!(report.removed.is_empty(), "{:?}", report.removed);
    Ok(())
}
