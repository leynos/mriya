//! Recording a refreshed server's root volume through the API that owns it.
//!
//! The Instances API can omit `volume_type` for an SBS root. Recording that
//! root as an Instance volume would later delete through an API that does not
//! own it, leaving the Block Storage volume allocated without an error. These
//! cases pin the family resolution that prevents it.

use anyhow::Result;
use rstest::rstest;

use super::{
    backend_fixture,
    cleanup_records::server,
    http_stub::{Reply, with_stub},
};
use crate::{
    ownership::{AllocationScope, Disposition, ResourceKind, ResourceLedger},
    scaleway::{ScalewayBackend, ScalewayBackendError, lifecycle::models::ServerModel},
};

/// A fresh in-memory ledger scoped to `zone`/`proj`.
fn ledger() -> ResourceLedger { ResourceLedger::in_memory(AllocationScope::new("zone", "proj")) }

/// An SBS server whose root reports no `volume_type`.
fn untyped_root_server() -> ServerModel {
    server(concat!(
        r#"{"id":"srv-1","zone":"zone","project":"proj","volumes":{"#,
        r#""0":{"id":"root","zone":"zone"}}}"#,
    ))
}

/// The Block Storage volume the provider reports for the untyped root.
fn block_root() -> Reply {
    Reply::new(
        200,
        concat!(
            r#"{"id":"root","status":"available","zone":"zone","#,
            r#""project_id":"proj","tags":[]}"#,
        ),
    )
}

/// Runs `record_server_creation` against a stub scripting `replies`, mapping a
/// recording failure onto a provider error so the reason stays visible.
async fn record_with(
    backend: ScalewayBackend,
    ledger: &ResourceLedger,
    server: &ServerModel,
    replies: Vec<Reply>,
) -> Result<(Result<(), ScalewayBackendError>, Vec<String>)> {
    with_stub(backend, replies, async |stubbed| {
        stubbed
            .record_server_creation(server, ledger)
            .await
            .map_err(|error| ScalewayBackendError::Provider {
                message: error.to_string(),
            })
    })
    .await
}

/// Scenario: the Instances API omits `volume_type` for an SBS root.
///
/// Invariant: the root is recorded through the Block Storage API the provider
/// reports it under, not as an Instance volume the Instances API does not own.
#[rstest]
#[tokio::test]
async fn an_untyped_root_is_recorded_through_the_api_that_owns_it(
    backend_fixture: ScalewayBackend,
) -> Result<()> {
    let ledger = ledger();
    let server = untyped_root_server();

    let (result, requests) =
        record_with(backend_fixture, &ledger, &server, vec![block_root()]).await?;

    result.expect("the SBS root is recorded");
    assert!(
        requests
            .first()
            .is_some_and(|request| request.starts_with("GET /block/v1/zones/zone/volumes/root")),
        "an untyped root must be resolved through the Block Storage API: {requests:?}"
    );
    assert_eq!(
        ledger
            .find(ResourceKind::BlockVolume, "root")
            .map(|entry| entry.disposition),
        Some(Disposition::Owned),
        "the SBS root must be recorded as a Block Storage volume"
    );
    assert!(
        ledger.find(ResourceKind::InstanceVolume, "root").is_none(),
        "the SBS root must not be recorded as an Instance volume"
    );
    Ok(())
}

/// Scenario: the Block Storage API does not know an untyped root.
///
/// Invariant: a definite 404 means the identifier belongs to the Instances
/// API, so the root is recorded there.
#[rstest]
#[tokio::test]
async fn an_untyped_root_unknown_to_block_storage_is_an_instance_volume(
    backend_fixture: ScalewayBackend,
) -> Result<()> {
    let ledger = ledger();
    let server = untyped_root_server();

    let (result, _requests) = record_with(
        backend_fixture,
        &ledger,
        &server,
        vec![Reply::new(404, "no such block volume")],
    )
    .await?;

    result.expect("the local root is recorded");
    assert_eq!(
        ledger
            .find(ResourceKind::InstanceVolume, "root")
            .map(|entry| entry.disposition),
        Some(Disposition::Owned)
    );
    Ok(())
}

/// Scenario: the Block Storage read fails for the untyped root.
///
/// Invariant: an undecidable family is reported rather than defaulted to
/// Instances, so cleanup never deletes through an API that may not own it.
#[rstest]
#[tokio::test]
async fn an_unresolved_root_family_is_reported_rather_than_guessed(
    backend_fixture: ScalewayBackend,
) -> Result<()> {
    let ledger = ledger();
    let server = untyped_root_server();

    let (result, _requests) = record_with(
        backend_fixture,
        &ledger,
        &server,
        vec![Reply::new(403, "denied")],
    )
    .await?;

    let error = result.expect_err("the family is unresolved");
    assert!(
        error.to_string().contains("could not be resolved"),
        "{error:?}"
    );
    assert!(
        ledger.find(ResourceKind::InstanceVolume, "root").is_none()
            && ledger.find(ResourceKind::BlockVolume, "root").is_none(),
        "an unresolved root must record no volume"
    );
    Ok(())
}
