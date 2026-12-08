//! SBS boot-volume and create-response cases through the real wrappers.
//!
//! These exercise the explicit `sbs_volume` boot entry, the local response
//! model that tolerates a missing root `name` and a null size, and the cleanup
//! hand-off when that model cannot read the body.

use anyhow::{Context, Result};
use rstest::rstest;

use super::{
    backend_fixture,
    base_request,
    http_stub::{Reply, only_request, request_body, with_stub},
    instances::{created_instance, local_plan},
};
use crate::{
    backend::InstanceRequest,
    boot_volume::{BootVolumePlan, BootVolumeType, CompatibilityDefault},
    scaleway::{ScalewayBackend, ScalewayBackendError},
};

/// Scenario: creating an instance with a Block Storage boot volume.
///
/// Invariant: the `volumes["0"]` entry carries `sbs_volume`, the planned byte
/// size, and the boot flag, so the provider creates the disk that was priced
/// rather than one of its defaults.
#[rstest]
#[tokio::test]
async fn create_instance_stopped_sends_an_sbs_boot_volume(
    backend_fixture: ScalewayBackend,
    base_request: InstanceRequest,
) -> Result<()> {
    let plan = BootVolumePlan::new(
        BootVolumeType::Sbs,
        30_000_000_000,
        CompatibilityDefault::default(),
    );
    let (result, requests) =
        with_stub(backend_fixture, vec![created_instance()], async |backend| {
            backend
                .create_instance_stopped(
                    &base_request,
                    &super::resolved_boot("img-test", &plan),
                    &super::test_ledger(),
                )
                .await
        })
        .await?;
    result?;
    let body = request_body(only_request(&requests)?)?;
    assert_eq!(
        body.pointer("/volumes/0").context("boot entry missing")?,
        &serde_json::json!({
            "volume_type": "sbs_volume",
            "size": 30_000_000_000u64,
            "boot": true,
        })
    );
    Ok(())
}

/// An SBS create-response fixture and the identifiers it must yield.
#[derive(Clone, Copy)]
enum SbsResponse {
    /// The minimal handwritten shape.
    Synthetic,
    /// The recorded full provider shape.
    Recorded,
}

impl SbsResponse {
    /// The response body, expected server identifier and expected root
    /// identifier for this fixture.
    fn facts(self) -> (&'static str, &'static str, &'static str) {
        match self {
            Self::Synthetic => (
                include_str!("fixtures/create-server-sbs.json"),
                "srv-1",
                "vol-root",
            ),
            Self::Recorded => (
                include_str!("fixtures/create-server-sbs-recorded.json"),
                "srv-sbs-recorded",
                "vol-sbs-root-recorded",
            ),
        }
    }
}

/// Scenario: the provider answers a create with a Block Storage root volume.
///
/// Invariant: both the synthetic minimal shape and the recorded full provider
/// shape decode even though the root reports `"size": null`, and the boot entry
/// is found by its flag. The recorded shape additionally omits the root's
/// `name`. The SDK's instance type requires both, which is why creation uses a
/// local model.
#[rstest]
#[case::synthetic(SbsResponse::Synthetic)]
#[case::recorded(SbsResponse::Recorded)]
#[tokio::test]
async fn create_instance_stopped_decodes_an_sbs_create_response(
    backend_fixture: ScalewayBackend,
    base_request: InstanceRequest,
    #[case] response: SbsResponse,
) -> Result<()> {
    let (body, expected_server_id, expected_root_id) = response.facts();
    let sbs_response = Reply::new(201, body.to_owned());
    let plan = BootVolumePlan::new(
        BootVolumeType::Sbs,
        20_000_000_000,
        CompatibilityDefault::default(),
    );

    let (result, _) = with_stub(backend_fixture, vec![sbs_response], async |backend| {
        backend
            .create_instance_stopped(
                &base_request,
                &super::resolved_boot("img-test", &plan),
                &super::test_ledger(),
            )
            .await
    })
    .await?;

    let server = result?;
    assert_eq!(server.id, expected_server_id);
    let (index, volume) = server
        .boot_volume()
        .context("the create response boot entry should decode")?
        .context("the create response should carry a boot volume")?;
    assert_eq!(index, "0");
    assert_eq!(volume.id, expected_root_id);
    assert_eq!(volume.volume_type.as_deref(), Some("sbs_volume"));
    assert_eq!(volume.size, None, "an SBS entry reports no size here");
    Ok(())
}

/// Scenario: the provider creates a server but answers with a body this client
/// cannot decode.
///
/// Invariant: the identifier is read from the body and the server is deleted
/// best-effort, because an unreadable response does not un-create a billing
/// server.
#[rstest]
#[tokio::test]
async fn an_unreadable_create_response_deletes_the_server(
    backend_fixture: ScalewayBackend,
    base_request: InstanceRequest,
) -> Result<()> {
    let unreadable = Reply::new(
        201,
        String::from(r#"{"server":{"id":"srv-orphan","state":42}}"#),
    );
    let deleted = Reply::new(204, String::new());

    let (result, requests) = with_stub(
        backend_fixture,
        vec![unreadable, deleted],
        async |backend| {
            backend
                .create_instance_stopped(
                    &base_request,
                    &super::resolved_boot("img-test", &local_plan()),
                    &super::test_ledger(),
                )
                .await
        },
    )
    .await?;

    let error = result.expect_err("an unreadable response must fail the create");
    let ScalewayBackendError::UnreadableCreateResponse(details) = &error else {
        panic!("expected an unreadable-response failure, got {error:?}");
    };
    assert_eq!(details.server_id, "srv-orphan");
    assert_eq!(details.zone, "zone");
    assert!(
        details.teardown_failure.is_none(),
        "the accepted delete must leave no teardown failure: {:?}",
        details.teardown_failure
    );
    assert_eq!(requests.len(), 2, "the server should have been deleted");
    let cleanup = requests.get(1).context("cleanup request missing")?;
    assert!(cleanup.starts_with("DELETE "), "{cleanup}");
    assert!(
        cleanup.contains("srv-orphan"),
        "the cleanup should target the parsed id: {cleanup}"
    );
    Ok(())
}

/// Scenario: the create response is not JSON at all.
///
/// Invariant: with no identifier the failure says the server was not cleaned
/// up, so an operator knows to look for it, and no blind delete is attempted.
#[rstest]
#[tokio::test]
async fn a_non_json_create_response_reports_the_unclean_server(
    backend_fixture: ScalewayBackend,
    base_request: InstanceRequest,
) -> Result<()> {
    let unreadable = Reply::new(201, String::from("<html>proxy error</html>"));

    let (result, requests) = with_stub(backend_fixture, vec![unreadable], async |backend| {
        backend
            .create_instance_stopped(
                &base_request,
                &super::resolved_boot("img-test", &local_plan()),
                &super::test_ledger(),
            )
            .await
    })
    .await?;

    let error = result.expect_err("a non-JSON response must fail the create");
    let message = error.to_string();
    assert!(message.contains("not cleaned up"), "{message}");
    assert_eq!(requests.len(), 1, "no delete can be aimed without an id");
    Ok(())
}
