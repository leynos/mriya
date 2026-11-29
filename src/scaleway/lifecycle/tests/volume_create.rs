//! Tests for ambiguous volume creation and reconciliation.

use anyhow::Result;
use rstest::rstest;

use super::{
    backend_fixture,
    http_stub::{Reply, with_stub},
    ledger,
};
use crate::{
    scaleway::{ScalewayBackend, ScalewayBackendError},
    volume::VolumeRequest,
};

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

#[rstest]
#[tokio::test]
async fn an_ambiguous_create_is_reconciled_by_tag(backend_fixture: ScalewayBackend) -> Result<()> {
    let ledger = ledger();
    let tag = ledger.tag();
    let (result, requests) = with_stub(
        backend_fixture,
        vec![
            Reply {
                status: 500,
                body: String::from("gateway"),
            },
            Reply {
                status: 200,
                body: String::from(r#"{"volumes":[]}"#),
            },
            Reply {
                status: 200,
                body: tagged_volume_page("vol-recon", tag.as_str()),
            },
            Reply {
                status: 200,
                body: String::from(r#"{"volumes":[]}"#),
            },
        ],
        async |backend| {
            backend
                .create_volume(
                    &VolumeRequest::new("cache", 10_000_000_000, "zone", "proj"),
                    &ledger,
                )
                .await
        },
    )
    .await?;

    let handle = result?;
    assert_eq!(handle.id, "vol-recon");
    assert_eq!(
        ledger
            .find(crate::ownership::ResourceKind::InstanceVolume, "vol-recon")
            .map(|entry| entry.disposition),
        Some(crate::ownership::Disposition::Owned)
    );
    assert_eq!(requests.len(), 4);
    Ok(())
}

#[rstest]
#[tokio::test]
async fn a_blank_created_id_is_reconciled_by_tag(backend_fixture: ScalewayBackend) -> Result<()> {
    let ledger = ledger();
    let tag = ledger.tag();
    let (result, _) = with_stub(
        backend_fixture,
        vec![
            Reply {
                status: 201,
                body: String::from(r#"{"volume":{"id":"  ","zone":"zone"}}"#),
            },
            Reply {
                status: 200,
                body: String::from(r#"{"volumes":[]}"#),
            },
            Reply {
                status: 200,
                body: tagged_volume_page("vol-recon", tag.as_str()),
            },
            Reply {
                status: 200,
                body: String::from(r#"{"volumes":[]}"#),
            },
        ],
        async |backend| {
            backend
                .create_volume(
                    &VolumeRequest::new("cache", 10_000_000_000, "zone", "proj"),
                    &ledger,
                )
                .await
        },
    )
    .await?;

    assert_eq!(result?.id, "vol-recon");
    Ok(())
}

#[rstest]
#[tokio::test]
async fn an_unreadable_success_body_is_reconciled(backend_fixture: ScalewayBackend) -> Result<()> {
    let ledger = ledger();
    let tag = ledger.tag();
    let (result, _) = with_stub(
        backend_fixture,
        vec![
            Reply {
                status: 201,
                body: String::from("not-json"),
            },
            Reply {
                status: 200,
                body: String::from(r#"{"volumes":[]}"#),
            },
            Reply {
                status: 200,
                body: tagged_volume_page("vol-recon", tag.as_str()),
            },
            Reply {
                status: 200,
                body: String::from(r#"{"volumes":[]}"#),
            },
        ],
        async |backend| {
            backend
                .create_volume(
                    &VolumeRequest::new("cache", 10_000_000_000, "zone", "proj"),
                    &ledger,
                )
                .await
        },
    )
    .await?;

    assert_eq!(result?.id, "vol-recon");
    Ok(())
}

#[rstest]
#[tokio::test]
async fn a_created_volume_in_another_zone_is_rejected(
    backend_fixture: ScalewayBackend,
) -> Result<()> {
    let ledger = ledger();
    let (result, _) = with_stub(
        backend_fixture,
        vec![Reply {
            status: 201,
            body: String::from(r#"{"volume":{"id":"vol-1","zone":"elsewhere"}}"#),
        }],
        async |backend| {
            backend
                .create_volume(
                    &VolumeRequest::new("cache", 10_000_000_000, "zone", "proj"),
                    &ledger,
                )
                .await
        },
    )
    .await?;

    let error = result.expect_err("a contradicting zone must be rejected");
    assert!(
        matches!(error, ScalewayBackendError::Provider { .. }),
        "{error:?}"
    );
    Ok(())
}

#[rstest]
#[tokio::test]
async fn an_unreconciled_create_reports_an_unknown_outcome(
    backend_fixture: ScalewayBackend,
) -> Result<()> {
    let ledger = ledger();
    // The reconciliation lookup is denied, which is not proof of absence, so
    // the outcome stays unknown rather than being reported as a rejection.
    let replies = vec![
        Reply {
            status: 500,
            body: String::from("gateway"),
        },
        Reply {
            status: 403,
            body: String::from(r#"{"message":"denied","type":"error"}"#),
        },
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
async fn a_connection_failure_is_not_reconciled(backend_fixture: ScalewayBackend) -> Result<()> {
    let ledger = ledger();
    // Port 9 is closed, so the request never reaches a provider.
    let (result, requests) = with_stub(backend_fixture, Vec::new(), async |backend| {
        backend
            .create_volume(
                &VolumeRequest::new("cache", 10_000_000_000, "zone", "proj"),
                &ledger,
            )
            .await
    })
    .await?;
    let error = result.expect_err("a connection failure must be reported");
    assert!(
        matches!(error, ScalewayBackendError::Provider { .. }),
        "{error:?}"
    );
    assert!(matches!(ledger.entries().as_slice(), []));
    assert_eq!(requests.len(), 0);
    Ok(())
}
