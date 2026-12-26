//! Reconciliation tests for a create whose response was lost.
//!
//! The create is answered with a malformed success or a server error, then the
//! backend lists by the per-attempt tag and must delete only a volume that the
//! response proves it owns.

use std::sync::Arc;

use anyhow::{Context, Result, ensure};
use rstest::rstest;

use super::{
    backend_fixture,
    http_stub::{Reply, request_body, request_url, with_stub},
    volumes::{volume_reply, volume_types},
};
use crate::{
    provisioning::{ProvisioningReporter, ReconciliationOutcome, VolumeReconciliation},
    scaleway::{ScalewayBackend, ScalewayBackendError},
    test_support::{RecordingReporter, ReportEvent},
    volume::{VolumeHandle, VolumeRequest},
};

/// Runs a create answered with a malformed success, then reconciled against
/// `listing`.
async fn reconcile_against(
    backend: ScalewayBackend,
    listing: Reply,
) -> Result<(Result<VolumeHandle, ScalewayBackendError>, Vec<String>)> {
    with_stub(
        backend,
        vec![
            volume_types(),
            Reply::new(200, String::from("not a volume")),
            listing,
        ],
        async |stubbed| {
            stubbed
                .create_volume(&VolumeRequest::new("cache", 20_000_000_000, "zone", "proj"))
                .await
        },
    )
    .await
}

/// Extracts the attempt tag from a captured create request.
pub(super) fn attempt_tag(create: &str) -> Result<String> {
    let body = request_body(create)?;
    body.get("tags")
        .and_then(|value| value.as_array())
        .and_then(|tags| tags.last())
        .and_then(|tag| tag.as_str())
        .map(str::to_owned)
        .with_context(|| format!("create body has no attempt tag: {body}"))
}

/// Runs a reconciliation whose listing is `listing` and reports its failure.
///
/// Returns the attempt tag and the rendered error, so a case can assert both
/// without repeating the captured-request lookup.
async fn reconcile_failure(backend: ScalewayBackend, listing: Reply) -> Result<(String, String)> {
    let (result, requests) = reconcile_against(backend, listing).await?;
    let create = requests.get(1).context("create request missing")?;
    let tag = attempt_tag(create)?;
    let error = result
        .expect_err("the reconciliation should fail")
        .to_string();
    Ok((tag, error))
}

/// A listing that contains the fixture volume carrying the attempt tag.
fn listing_with_the_volume() -> Reply {
    let fixture = include_str!("fixtures/block-volume-available.json").replace(
        "\"tags\": [\"mriya\", \"cache\"]",
        "\"tags\": [\"mriya\", \"cache\", \"{{tag}}\"]",
    );
    volume_reply(&format!("{{\"volumes\":[{fixture}],\"total_count\":1}}"))
}

/// A listing whose volume does not carry the attempt tag.
fn listing_with_a_foreign_volume() -> Reply {
    volume_reply(&format!(
        "{{\"volumes\":[{}],\"total_count\":1}}",
        include_str!("fixtures/block-volume-available.json")
    ))
}

/// Attaches `reporter` to `backend_fixture` for observation assertions.
fn backend_with_reporter(
    backend_fixture: ScalewayBackend,
    reporter: &RecordingReporter,
) -> ScalewayBackend {
    backend_fixture.with_reporter(Arc::new(reporter.clone()) as Arc<dyn ProvisioningReporter>)
}

/// Collects the reconciliation observations recorded by `reporter`.
fn reconciliation_events(reporter: &RecordingReporter) -> Vec<VolumeReconciliation> {
    reporter
        .events()
        .into_iter()
        .filter_map(|event| match event {
            ReportEvent::VolumeReconciliation(reconciliation) => Some(reconciliation),
            _ => None,
        })
        .collect()
}

/// Asserts the create, tag-filtered listing and delete requests in order.
fn assert_reconciliation_requests(requests: &[String], tag: &str) -> Result<()> {
    let listing = requests.get(2).context("reconciliation listing missing")?;
    ensure!(
        listing.starts_with("GET "),
        "listing should be a GET: {listing}"
    );
    let url = request_url(listing)?;
    ensure!(
        url.path() == "/block/v1/zones/zone/volumes",
        "unexpected listing path: {}",
        url.path()
    );
    ensure!(
        url.query_pairs()
            .any(|(key, value)| key == "tags" && value == tag),
        "listing should filter by {tag}: {listing}"
    );
    ensure!(
        url.query_pairs()
            .any(|(key, value)| key == "include_deleted" && value == "false"),
        "listing must exclude soft-deleted volumes: {listing}"
    );
    let delete = requests.get(3).context("delete request missing")?;
    ensure!(
        delete.starts_with("DELETE "),
        "delete should be a DELETE: {delete}"
    );
    let delete_url = request_url(delete)?;
    ensure!(
        delete_url.path() == "/block/v1/zones/zone/volumes/11111111-1111-1111-1111-111111111111",
        "unexpected delete path: {}",
        delete_url.path()
    );
    Ok(())
}

/// Scenario: the create response is successful but malformed.
///
/// Invariant: the provider may have created the volume, so the backend lists
/// by the attempt tag and deletes the volume that carries it.
#[rstest]
#[tokio::test]
async fn create_volume_reconciles_a_malformed_success(
    backend_fixture: ScalewayBackend,
) -> Result<()> {
    let reporter = RecordingReporter::new();
    let backend = backend_with_reporter(backend_fixture, &reporter);
    let (result, requests) = with_stub(
        backend,
        vec![
            volume_types(),
            Reply::new(200, String::from("not a volume")),
            listing_with_the_volume(),
            Reply::new(204, String::new()),
        ],
        async |client| {
            client
                .create_volume(&VolumeRequest::new("cache", 20_000_000_000, "zone", "proj"))
                .await
        },
    )
    .await?;

    let error = result.expect_err("an unreadable create response must fail");
    assert!(
        error
            .to_string()
            .contains("deleted volume 11111111-1111-1111-1111-111111111111"),
        "{error}"
    );
    let create = requests.get(1).context("create request missing")?;
    let tag = attempt_tag(create)?;
    assert_reconciliation_requests(&requests, &tag)?;
    assert_eq!(
        reconciliation_events(&reporter),
        vec![
            VolumeReconciliation {
                attempt_tag: tag.clone(),
                volume_id: Some(String::from("11111111-1111-1111-1111-111111111111")),
                outcome: ReconciliationOutcome::ListedTaggedVolume,
            },
            VolumeReconciliation {
                attempt_tag: tag,
                volume_id: Some(String::from("11111111-1111-1111-1111-111111111111")),
                outcome: ReconciliationOutcome::Deleted,
            },
        ]
    );
    Ok(())
}

/// Scenario: the create request returns a status that may still have created
/// the volume.
///
/// Invariant: a 5xx or a readable 3xx is not a client error, so neither proves
/// the request was refused and both take the same reconciliation route as a
/// lost response.
#[rstest]
#[case::server_error(500, "{}")]
#[case::readable_redirect(302, "moved")]
#[tokio::test]
async fn create_volume_reconciles_an_uncertain_status(
    backend_fixture: ScalewayBackend,
    #[case] status: u16,
    #[case] body: &str,
) -> Result<()> {
    let (result, requests) = with_stub(
        backend_fixture,
        vec![
            volume_types(),
            Reply::new(status, String::from(body)),
            listing_with_the_volume(),
            Reply::new(204, String::new()),
        ],
        async |backend| {
            backend
                .create_volume(&VolumeRequest::new("cache", 20_000_000_000, "zone", "proj"))
                .await
        },
    )
    .await?;

    let error = result.expect_err("an uncertain status must fail the create");
    assert!(
        error
            .to_string()
            .contains("deleted volume 11111111-1111-1111-1111-111111111111"),
        "{error}"
    );
    assert_eq!(requests.len(), 4, "{requests:?}");
    Ok(())
}

/// Scenario: the reconciliation listing itself fails.
///
/// Invariant: the error names the attempt tag and volume name so the operator
/// can find and delete a volume the backend could not verify.
#[rstest]
#[tokio::test]
async fn create_volume_reports_an_unverifiable_reconciliation(
    backend_fixture: ScalewayBackend,
) -> Result<()> {
    let (tag, error) =
        reconcile_failure(backend_fixture, Reply::new(500, String::from("{}"))).await?;

    assert!(error.contains(&tag), "{error}");
    assert!(error.contains("named cache"), "{error}");
    Ok(())
}

/// Scenario: reconciliation finds no volume yet.
///
/// Invariant: an empty listing does not prove that a timed-out create never
/// happened, so the error keeps the attempt tag and recovery instructions.
#[rstest]
#[tokio::test]
async fn create_volume_reports_an_in_flight_create(backend_fixture: ScalewayBackend) -> Result<()> {
    let reporter = RecordingReporter::new();
    let backend = backend_with_reporter(backend_fixture, &reporter);
    let (result, requests) =
        reconcile_against(backend, volume_reply("{\"volumes\":[],\"total_count\":0}")).await?;

    let create = requests.get(1).context("create request missing")?;
    let tag = attempt_tag(create)?;
    let error = result
        .expect_err("an in-flight create must fail")
        .to_string();
    assert!(error.contains(&tag), "{error}");
    assert!(error.contains("can still be in flight"), "{error}");
    assert_eq!(requests.len(), 3, "{requests:?}");
    let reconciliations = reconciliation_events(&reporter);
    assert_eq!(
        reconciliations,
        vec![VolumeReconciliation {
            attempt_tag: tag,
            volume_id: None,
            outcome: ReconciliationOutcome::NoTaggedVolume,
        }]
    );
    Ok(())
}

/// Scenario: the reconciliation listing omits the volumes field.
///
/// Invariant: an incomplete response is not an empty list, so the error says
/// the outcome could not be verified and names the attempt tag.
#[rstest]
#[tokio::test]
async fn create_volume_treats_an_incomplete_listing_as_unverified(
    backend_fixture: ScalewayBackend,
) -> Result<()> {
    let (tag, error) =
        reconcile_failure(backend_fixture, volume_reply("{\"total_count\":1}")).await?;

    assert!(error.contains("could not verify"), "{error}");
    assert!(error.contains(&tag), "{error}");
    Ok(())
}

/// Scenario: reconciliation lists a volume whose identifier is empty.
///
/// Invariant: no delete request addresses an unusable ID, and both the refusal
/// and the attempt tag needed to locate the allocation appear in the error.
#[rstest]
#[tokio::test]
async fn create_volume_refuses_an_unusable_listed_id_with_the_attempt_tag(
    backend_fixture: ScalewayBackend,
) -> Result<()> {
    let listing = volume_reply(concat!(
        "{\"volumes\":[{\"id\":\"\",\"name\":\"mriya-cache\",",
        "\"type\":\"sbs_5k\",\"size\":20000000000,\"project_id\":\"proj\",",
        "\"zone\":\"zone\",\"status\":\"available\",",
        "\"tags\":[\"mriya\",\"cache\",\"{{attempt_tag}}\"],\"references\":[]}],",
        "\"total_count\":1}"
    ));
    let (tag, error) = reconcile_failure(backend_fixture, listing).await?;

    assert!(error.contains("without a usable identifier"), "{error}");
    assert!(
        error.contains(&tag),
        "the attempt tag must be retained: {error}"
    );
    Ok(())
}

/// Scenario: the listing returns a volume without the attempt tag.
///
/// Invariant: a volume the response does not prove is owned by this attempt is
/// never deleted, even when the provider's filter returned it.
#[rstest]
#[tokio::test]
async fn create_volume_refuses_a_foreign_listing(backend_fixture: ScalewayBackend) -> Result<()> {
    let (result, requests) = with_stub(
        backend_fixture,
        vec![
            volume_types(),
            Reply::new(200, String::from("not a volume")),
            listing_with_a_foreign_volume(),
        ],
        async |backend| {
            backend
                .create_volume(&VolumeRequest::new("cache", 20_000_000_000, "zone", "proj"))
                .await
        },
    )
    .await?;

    let error = result
        .expect_err("a foreign volume must not be deleted")
        .to_string();
    assert!(error.contains("refusing to delete volume"), "{error}");
    assert_eq!(
        requests.len(),
        3,
        "no delete request should be sent: {requests:?}"
    );
    Ok(())
}

/// Scenario: a create failure is classified by its response status.
///
/// Invariant: only a client error proves the request was refused, so only the
/// other statuses may notify the uncertainty sink.
#[rstest]
#[case(400, false)]
#[case(409, false)]
#[case(500, true)]
#[case(503, true)]
fn a_create_failure_is_uncertain_only_outside_client_errors(
    #[case] code: u16,
    #[case] expected: bool,
) {
    let status = reqwest::StatusCode::from_u16(code).expect("a valid status code");
    assert_eq!(
        super::super::volume_create::may_have_created(status),
        expected
    );
}
