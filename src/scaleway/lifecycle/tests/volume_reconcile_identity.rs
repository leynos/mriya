//! Reconciliation tests for a create response with mismatched identity.
//!
//! A successful body that names another zone or project, or omits the
//! per-attempt tag, is not trusted as a handle; the backend reconciles through
//! the attempt tag instead.

use anyhow::{Context as _, Result};
use rstest::rstest;

use super::{
    backend_fixture,
    http_stub::{Reply, with_stub},
    volume_reconcile::attempt_tag,
    volumes::{created_volume, volume_reply, volume_types},
};
use crate::{scaleway::ScalewayBackend, volume::VolumeRequest};

/// Scenario: a successful create body does not identify the requested volume.
///
/// Invariant: a body naming another zone or project, or lacking the attempt
/// tag, is not trusted as a handle; the backend reconciles through the tag and
/// never reports a volume outside this request's ownership.
#[rstest]
#[case::zone("\"zone\": \"zone\"", "\"zone\": \"other\"", "not the requested zone")]
#[case::project(
    "\"project_id\": \"proj\"",
    "\"project_id\": \"other\"",
    "not the requested project"
)]
#[case::tag(
    "\"tags\": [\"mriya\", \"cache\", \"{{attempt_tag}}\"]",
    "\"tags\": [\"mriya\", \"cache\"]",
    "did not carry attempt tag"
)]
#[tokio::test]
async fn create_volume_reconciles_a_mismatched_identity(
    backend_fixture: ScalewayBackend,
    #[case] from: &str,
    #[case] to: &str,
    #[case] expected: &str,
) -> Result<()> {
    let success = Reply::new(200, created_volume().body.replace(from, to));
    let (result, requests) = with_stub(
        backend_fixture,
        vec![
            volume_types(),
            success,
            volume_reply("{\"volumes\":[],\"total_count\":0}"),
        ],
        async |backend| {
            backend
                .create_volume(&VolumeRequest::new("cache", 20_000_000_000, "zone", "proj"))
                .await
        },
    )
    .await?;

    let error = result
        .expect_err("an inconsistent identity must not become a usable handle")
        .to_string();
    assert!(error.contains(expected), "{error}");
    let create = requests.get(1).context("create request missing")?;
    let tag = attempt_tag(create)?;
    assert!(error.contains(&tag), "{error}");
    assert_eq!(
        requests.len(),
        3,
        "the response must trigger attempt-tag reconciliation: {requests:?}"
    );
    Ok(())
}
