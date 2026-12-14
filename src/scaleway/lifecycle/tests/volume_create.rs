//! Tests for ambiguous volume creation and reconciliation.

use anyhow::Result;
use rstest::rstest;

use super::{
    backend_fixture,
    http_stub::{Reply, with_stub},
    test_ledger,
};
use crate::{
    ownership::{AllocationScope, Disposition, PendingCreate, ResourceKind, ResourceLedger},
    scaleway::{ScalewayBackend, ScalewayBackendError},
    volume::VolumeRequest,
};

/// The cache-volume request shared by every create case.
fn volume_request() -> VolumeRequest { VolumeRequest::new("cache", 10_000_000_000, "zone", "proj") }

/// Builds a volume list page containing `id` with allocation `tag`.
fn tagged_volume_page(id: &str, tag: &str) -> String {
    serde_json::json!({
        "volumes": [{
            "id": id,
            "zone": "zone",
            "volume_type": "b_ssd",
            "tags": [tag],
        }]
    })
    .to_string()
}

/// Builds an empty Instances API volume page.
fn empty_volume_page() -> Reply { Reply::new(200, r#"{"volumes":[]}"#) }

/// Builds the replies for a create that must be reconciled by allocation tag.
fn reconciliation_replies(create: Reply, tag: &str) -> Vec<Reply> {
    vec![
        create,
        empty_volume_page(),
        Reply::new(200, tagged_volume_page("vol-recon", tag)),
        empty_volume_page(),
    ]
}

#[rstest]
#[case::provider_error(500, "gateway")]
#[case::blank_created_id(201, r#"{"volume":{"id":"  ","zone":"zone"}}"#)]
#[case::unreadable_success_body(201, "not-json")]
#[tokio::test]
async fn a_failed_or_unreadable_create_is_reconciled_by_tag(
    backend_fixture: ScalewayBackend,
    #[case] status: u16,
    #[case] body: &str,
) -> Result<()> {
    let ledger = test_ledger();
    let replies = reconciliation_replies(Reply::new(status, body), ledger.tag().as_str());
    let (result, requests) = with_stub(backend_fixture, replies, async |backend| {
        backend.create_volume(&volume_request(), &ledger).await
    })
    .await?;

    let handle = result?;
    assert_eq!(handle.id, "vol-recon");
    assert_eq!(
        ledger
            .find(ResourceKind::InstanceVolume, "vol-recon")
            .map(|entry| entry.disposition),
        Some(Disposition::Owned)
    );
    assert_eq!(requests.len(), 4);
    Ok(())
}

/// Scenario: the volume request addresses a different scope from the ledger.
///
/// Invariant: the create is refused before any journal write or provider
/// request, because the POST and tag reconciliation would otherwise address
/// different coordinates.
#[rstest]
#[tokio::test]
async fn a_volume_scope_mismatch_is_refused_before_any_request(
    backend_fixture: ScalewayBackend,
) -> Result<()> {
    let ledger = ResourceLedger::in_memory(AllocationScope::new("elsewhere", "other"));

    let (result, requests) = with_stub(backend_fixture, Vec::new(), async |backend| {
        backend.create_volume(&volume_request(), &ledger).await
    })
    .await?;

    let error = result.expect_err("a mismatched scope must be refused");
    assert!(
        matches!(
            error,
            ScalewayBackendError::Validation(ref message)
                if message.contains("elsewhere") && message.contains("zone")
        ),
        "{error:?}"
    );
    assert!(
        requests.is_empty(),
        "no provider request may precede the scope check: {requests:?}"
    );
    assert!(
        ledger.entries().is_empty(),
        "no journal entry may be written"
    );
    Ok(())
}

#[rstest]
#[tokio::test]
async fn a_created_volume_in_another_zone_stays_unknown(
    backend_fixture: ScalewayBackend,
) -> Result<()> {
    let ledger = test_ledger();
    let (result, _) = with_stub(
        backend_fixture,
        vec![Reply::new(
            201,
            r#"{"volume":{"id":"vol-1","zone":"elsewhere"}}"#,
        )],
        async |backend| backend.create_volume(&volume_request(), &ledger).await,
    )
    .await?;

    let error = result.expect_err("a contradicting zone cannot be reported settled");
    assert!(
        matches!(
            error,
            ScalewayBackendError::AllocationOutcomeUnknown { ref detail, .. }
                if detail.contains("elsewhere")
        ),
        "{error:?}"
    );
    assert!(
        ledger.has_unknown_outcome(),
        "the create must mark its outcome unknown for recovery"
    );
    assert_eq!(
        ledger.pending_create(),
        Some(PendingCreate::Volume),
        "the in-flight marker must survive an unknown outcome"
    );
    Ok(())
}

#[rstest]
#[tokio::test]
async fn an_unreconciled_create_reports_an_unknown_outcome(
    backend_fixture: ScalewayBackend,
) -> Result<()> {
    let ledger = test_ledger();
    // The reconciliation lookup is denied, which is not proof of absence, so
    // the outcome stays unknown rather than being reported as a rejection.
    let replies = vec![
        Reply::new(500, "gateway"),
        Reply::new(403, r#"{"message":"denied","type":"error"}"#),
    ];
    let (result, _) = with_stub(backend_fixture, replies, async |backend| {
        backend
            .create_volume(
                &VolumeRequest::new("cache", 10_000_000_000, "zone", "proj"),
                &ledger,
            )
            .await
    })
    .await?;

    let error = result.expect_err("no tag match must be unknown");
    assert!(
        matches!(error, ScalewayBackendError::AllocationOutcomeUnknown { .. }),
        "{error:?}"
    );
    assert!(ledger.has_unknown_outcome());
    Ok(())
}

#[rstest]
#[tokio::test]
async fn a_connection_failure_is_not_reconciled(
    mut backend_fixture: ScalewayBackend,
) -> Result<()> {
    let ledger = test_ledger();
    // Bind a loopback port and release it immediately, so a connection attempt
    // is refused rather than racing with a stub listener that may already have
    // been dropped. Pointing the backend at that address keeps the outcome a
    // deterministic connect error.
    let listener = std::net::TcpListener::bind("127.0.0.1:0")?;
    let address = listener.local_addr()?;
    drop(listener);
    let base = format!("http://{address}");
    backend_fixture.instance_api_base = format!("{base}/instance/v1");
    backend_fixture.block_api_base = format!("{base}/block/v1");

    let result = backend_fixture
        .create_volume(&volume_request(), &ledger)
        .await;
    let error = result.expect_err("a connection failure must be reported");
    let ScalewayBackendError::Provider { message } = &error else {
        anyhow::bail!("a connection failure must be a provider error: {error:?}");
    };
    assert!(message.contains("create volume: Request:"), "{message}");
    assert!(matches!(ledger.entries().as_slice(), []));
    Ok(())
}
