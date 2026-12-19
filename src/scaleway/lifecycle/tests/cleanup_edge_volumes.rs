//! Volume-specific cleanup branches that report residue.
//!
//! A volume that cannot be read, deleted, or waited for must surface as
//! residual state, and a preserved volume must never be deleted.

use anyhow::Result;
use rstest::rstest;

use super::{
    backend_fixture,
    cleanup_flow::{NO_CONTENT, cleanup_unchecked, ledger_with},
    http_stub::Reply,
};
use crate::{
    ownership::{Disposition, ResourceRef},
    scaleway::ScalewayBackend,
};

/// The block volume the provider reports as available.
const BLOCK_AVAILABLE: &str = concat!(
    r#"{"id":"vol-1","status":"available","zone":"zone","#,
    r#""project_id":"proj"}"#,
);

/// The same block volume still referenced by an instance.
const BLOCK_IN_USE: &str = concat!(
    r#"{"id":"vol-1","status":"in_use","zone":"zone","#,
    r#""project_id":"proj"}"#,
);

/// An owned detached Instances API volume.
const INSTANCE_VOLUME: &str = r#"{"volume":{"id":"vol-1","volume_type":"l_ssd","zone":"zone"}}"#;

#[rstest]
#[tokio::test]
async fn an_unreadable_preserved_volume_is_residual(
    backend_fixture: ScalewayBackend,
) -> Result<()> {
    let ledger = ledger_with(&[(
        ResourceRef::instance_volume("vol-cache", "zone"),
        Disposition::Retained,
    )]);
    let replies = vec![Reply::new(403, "denied")];

    let result = cleanup_unchecked(backend_fixture, &ledger, replies).await?;
    let failure = result.expect_err("a preserved volume must be verified");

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
async fn an_unreadable_owned_volume_is_residual(backend_fixture: ScalewayBackend) -> Result<()> {
    let ledger = ledger_with(&[(
        ResourceRef::instance_volume("vol-1", "zone"),
        Disposition::Owned,
    )]);
    let replies = vec![Reply::new(403, "denied")];

    let result = cleanup_unchecked(backend_fixture, &ledger, replies).await?;
    let failure = result.expect_err("an unreadable volume is residue");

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
async fn an_owned_volume_still_attached_is_residual(
    backend_fixture: ScalewayBackend,
) -> Result<()> {
    let ledger = ledger_with(&[(
        ResourceRef::instance_volume("vol-1", "zone"),
        Disposition::Owned,
    )]);
    let replies = vec![Reply::new(
        200,
        r#"{"volume":{"id":"vol-1","volume_type":"l_ssd","zone":"zone","server":{"id":"srv-1"}}}"#,
    )];

    let result = cleanup_unchecked(backend_fixture, &ledger, replies).await?;
    let failure = result.expect_err("a local volume cannot be deleted while attached");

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
async fn a_refused_volume_delete_is_residual(backend_fixture: ScalewayBackend) -> Result<()> {
    let ledger = ledger_with(&[(
        ResourceRef::instance_volume("vol-1", "zone"),
        Disposition::Owned,
    )]);
    let replies = vec![
        Reply::new(200, INSTANCE_VOLUME),
        Reply::new(500, "delete refused"),
    ];

    let result = cleanup_unchecked(backend_fixture, &ledger, replies).await?;
    let failure = result.expect_err("a volume that cannot be deleted is residue");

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
async fn a_volume_still_present_after_delete_is_residual(
    backend_fixture: ScalewayBackend,
) -> Result<()> {
    let ledger = ledger_with(&[(
        ResourceRef::instance_volume("vol-1", "zone"),
        Disposition::Owned,
    )]);
    let replies = vec![
        Reply::new(200, INSTANCE_VOLUME),
        Reply::new(204, NO_CONTENT),
        Reply::new(200, INSTANCE_VOLUME),
    ];

    let result = cleanup_unchecked(backend_fixture, &ledger, replies).await?;
    let failure = result.expect_err("a surviving volume is residue");

    assert!(
        failure
            .residual
            .iter()
            .any(|residual| residual.cause.contains("still present after deletion")),
        "{failure:?}"
    );
    Ok(())
}

#[rstest]
#[tokio::test]
async fn an_unreadable_block_volume_idle_wait_is_residual(
    backend_fixture: ScalewayBackend,
) -> Result<()> {
    let ledger = ledger_with(&[(
        ResourceRef::block_volume("vol-1", "zone"),
        Disposition::Owned,
    )]);
    let replies = vec![
        Reply::new(200, BLOCK_AVAILABLE),
        Reply::new(500, "read refused"),
    ];

    let result = cleanup_unchecked(backend_fixture, &ledger, replies).await?;
    let failure = result.expect_err("an unreadable idle wait is residue");

    assert!(
        failure
            .residual
            .iter()
            .any(|residual| residual.cause.contains("read refused")),
        "{failure:?}"
    );
    Ok(())
}

#[rstest]
#[tokio::test]
async fn an_unreadable_block_volume_in_use_wait_is_residual(
    backend_fixture: ScalewayBackend,
) -> Result<()> {
    let ledger = ledger_with(&[(
        ResourceRef::block_volume("vol-1", "zone"),
        Disposition::Owned,
    )]);
    let replies = vec![
        Reply::new(200, BLOCK_IN_USE),
        Reply::new(500, "read refused"),
    ];

    let result = cleanup_unchecked(backend_fixture, &ledger, replies).await?;
    let failure = result.expect_err("an unreadable in-use wait is residue");

    assert!(
        failure
            .residual
            .iter()
            .any(|residual| residual.cause.contains("read refused")),
        "{failure:?}"
    );
    Ok(())
}
