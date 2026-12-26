//! Recording a refreshed server's volumes through the API that owns them.
//!
//! The Instances API can omit `volume_type` for an SBS volume, root or
//! additional. Recording one as an Instance volume would later delete through
//! an API that does not own it, leaving the Block Storage volume allocated
//! without an error, or verify it through that API and report a volume that
//! still exists as missing. These cases pin the family resolution that
//! prevents both for every unrecorded attachment.

use anyhow::Result;
use rstest::rstest;

use super::{
    backend_fixture,
    cleanup_records::server,
    http_stub::{Reply, with_stub},
};
use crate::{
    ownership::{AllocationScope, Disposition, ResourceKind, ResourceLedger},
    scaleway::{
        ScalewayBackend,
        ScalewayBackendError,
        lifecycle::{
            models::ServerModel,
            records::{classify_unrecorded, record_unrecorded},
        },
    },
};

/// A fresh in-memory ledger scoped to `zone`/`proj`.
fn ledger() -> ResourceLedger { ResourceLedger::in_memory(AllocationScope::new("zone", "proj")) }

/// A ledger whose create response reported `root` as the allocation root.
fn ledger_with_reported_root(root: &str) -> ResourceLedger {
    let ledger = ledger();
    ledger
        .record_creation_durable(Vec::new(), Some(root))
        .expect("the in-memory ledger records create evidence");
    ledger
}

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

/// The Instances API row that agrees the untyped `id` is an SBS volume.
fn instance_sbs(id: &str) -> Reply {
    Reply::new(
        200,
        format!(r#"{{"volume":{{"id":"{id}","volume_type":"sbs_volume","zone":"zone"}}}}"#),
    )
}

/// An empty Block Storage listing page.
fn no_block_volumes() -> Reply { Reply::new(200, r#"{"volumes":[]}"#) }

/// Scenario: the Instances API omits `volume_type` for an SBS root.
///
/// Invariant: the root is recorded through the Block Storage API the provider
/// reports it under, not as an Instance volume the Instances API does not own.
#[rstest]
#[tokio::test]
async fn an_untyped_root_is_recorded_through_the_api_that_owns_it(
    backend_fixture: ScalewayBackend,
) -> Result<()> {
    let ledger = ledger_with_reported_root("root");

    let (result, requests) = classify_with(
        backend_fixture,
        &ledger,
        &untyped_root_server(),
        vec![instance_sbs("root"), block_root()],
    )
    .await?;

    result.expect("the SBS root is recorded");
    assert!(
        requests
            .iter()
            .any(|request| request.starts_with("GET /instance/v1/zones/zone/volumes/root"))
            && requests
                .iter()
                .any(|request| request.starts_with("GET /block/v1/zones/zone/volumes/root")),
        "an untyped root must resolve both API representations: {requests:?}"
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
    let ledger = ledger_with_reported_root("root");

    let (result, _requests) = classify_with(
        backend_fixture,
        &ledger,
        &untyped_root_server(),
        vec![
            Reply::new(
                200,
                r#"{"volume":{"id":"root","volume_type":"l_ssd","zone":"zone"}}"#,
            ),
            Reply::new(404, "no such block volume"),
            no_block_volumes(),
        ],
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
    let ledger = ledger_with_reported_root("root");

    let (result, _requests) = classify_with(
        backend_fixture,
        &ledger,
        &untyped_root_server(),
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

/// Scenario: a replacement volume occupies slot `"0"` after create.
///
/// Invariant: the replacement's family is resolved, but it is not owned merely
/// because it sits at the root index; create-time evidence names another id.
#[rstest]
#[tokio::test]
async fn a_replacement_root_is_borrowed_even_though_it_occupies_slot_zero(
    backend_fixture: ScalewayBackend,
) -> Result<()> {
    let ledger = ledger_with_reported_root("original-root");
    let server = server(concat!(
        r#"{"id":"srv-1","zone":"zone","project":"proj","volumes":{"#,
        r#""0":{"id":"replacement","zone":"zone"}}}"#,
    ));

    let (result, requests) = classify_with(
        backend_fixture,
        &ledger,
        &server,
        vec![
            instance_sbs("replacement"),
            Reply::new(
                200,
                concat!(
                    r#"{"id":"replacement","status":"available","zone":"zone","#,
                    r#""project_id":"proj","tags":[]}"#,
                ),
            ),
        ],
    )
    .await?;

    result.expect("the replacement is classified");
    assert!(
        requests
            .iter()
            .any(|request| request.starts_with("GET /instance/v1/zones/zone/volumes/replacement"))
            && requests
                .iter()
                .any(|request| request.starts_with("GET /block/v1/zones/zone/volumes/replacement")),
        "the replacement's family must be resolved through both APIs: {requests:?}"
    );
    assert_eq!(
        ledger
            .find(ResourceKind::BlockVolume, "replacement")
            .map(|entry| entry.disposition),
        Some(Disposition::Borrowed),
        "slot zero alone must not mark a replacement owned"
    );
    Ok(())
}

/// A server whose additional attachment at index `"1"` reports no type.
fn untyped_additional_server() -> ServerModel {
    server(concat!(
        r#"{"id":"srv-1","zone":"zone","project":"proj","volumes":{"#,
        r#""0":{"id":"root","volume_type":"l_ssd","zone":"zone"},"#,
        r#""1":{"id":"data","zone":"zone"}}}"#,
    ))
}

/// Runs the classifier and explicit record command against a stub scripting
/// `replies`, mapping a failure onto a provider error so the reason stays
/// visible.
async fn classify_with(
    backend: ScalewayBackend,
    ledger: &ResourceLedger,
    server: &ServerModel,
    replies: Vec<Reply>,
) -> Result<(Result<(), ScalewayBackendError>, Vec<String>)> {
    with_stub(backend, replies, async |stubbed| {
        classify_unrecorded(stubbed, server, ledger)
            .await
            .and_then(|records| record_unrecorded(ledger, records))
            .map_err(|error| ScalewayBackendError::Provider {
                message: error.to_string(),
            })
    })
    .await
}

/// Scenario: an additional attachment omits `volume_type` and is an SBS volume.
///
/// Invariant: the additional volume is recorded through the Block Storage API
/// that owns it, so cleanup verifies it there rather than reporting a volume
/// that still exists as missing.
#[rstest]
#[tokio::test]
async fn an_untyped_additional_volume_is_recorded_through_the_api_that_owns_it(
    backend_fixture: ScalewayBackend,
) -> Result<()> {
    let ledger = ledger();

    let (result, requests) = classify_with(
        backend_fixture,
        &ledger,
        &untyped_additional_server(),
        vec![
            instance_sbs("data"),
            Reply::new(
                200,
                concat!(
                    r#"{"id":"data","status":"available","zone":"zone","#,
                    r#""project_id":"proj","tags":[]}"#,
                ),
            ),
        ],
    )
    .await?;

    result.expect("the SBS attachment is recorded");
    assert!(
        requests
            .iter()
            .any(|request| request.starts_with("GET /block/v1/zones/zone/volumes/data")),
        "an untyped attachment must be resolved through the Block Storage API: {requests:?}"
    );
    assert_eq!(
        ledger
            .find(ResourceKind::BlockVolume, "data")
            .map(|entry| entry.disposition),
        Some(Disposition::Borrowed),
        "an additional SBS volume is recorded as borrowed under Block Storage"
    );
    assert!(
        ledger.find(ResourceKind::InstanceVolume, "data").is_none(),
        "an additional SBS volume must not be recorded as an Instance volume"
    );
    Ok(())
}

/// Scenario: the classifier alone handles an untyped additional attachment.
///
/// Invariant: the provider read resolves the family and returns a plan without
/// writing the ledger; only the explicit record command persists it.
#[rstest]
#[tokio::test]
async fn classifying_an_untyped_additional_volume_plans_without_recording(
    backend_fixture: ScalewayBackend,
) -> Result<()> {
    let ledger = ledger();
    let (result, requests) = with_stub(
        backend_fixture,
        vec![
            instance_sbs("data"),
            Reply::new(
                200,
                concat!(
                    r#"{"id":"data","status":"available","zone":"zone","#,
                    r#""project_id":"proj","tags":[]}"#,
                ),
            ),
        ],
        async |stubbed| {
            let records = classify_unrecorded(stubbed, &untyped_additional_server(), &ledger)
                .await
                .map_err(|error| ScalewayBackendError::Provider {
                    message: error.to_string(),
                })?;
            assert!(
                records
                    .entries()
                    .iter()
                    .any(|(resource, disposition)| resource.id() == "data"
                        && *disposition == Disposition::Borrowed),
                "the plan must name the untyped attachment: {:?}",
                records.entries()
            );
            assert!(
                ledger.find(ResourceKind::BlockVolume, "data").is_none(),
                "classification must not write the ledger"
            );
            Ok(())
        },
    )
    .await?;

    result.expect("classification reads the family");
    assert!(
        requests
            .iter()
            .any(|request| request.starts_with("GET /block/v1/zones/zone/volumes/data")),
        "the plan must resolve the family through Block Storage: {requests:?}"
    );
    Ok(())
}

/// Scenario: an additional attachment's family lookup cannot decide.
///
/// Invariant: the whole classification is refused rather than defaulting the
/// volume to Instances, and no record for it is written.
#[rstest]
#[tokio::test]
async fn an_unresolved_additional_family_is_reported_rather_than_guessed(
    backend_fixture: ScalewayBackend,
) -> Result<()> {
    let ledger = ledger();

    let (result, _requests) = classify_with(
        backend_fixture,
        &ledger,
        &untyped_additional_server(),
        vec![Reply::new(403, "denied")],
    )
    .await?;

    let error = result.expect_err("the family is unresolved");
    assert!(
        error.to_string().contains("could not be resolved"),
        "{error:?}"
    );
    assert!(
        ledger.find(ResourceKind::InstanceVolume, "data").is_none()
            && ledger.find(ResourceKind::BlockVolume, "data").is_none(),
        "an unresolved attachment must record no volume"
    );
    Ok(())
}
