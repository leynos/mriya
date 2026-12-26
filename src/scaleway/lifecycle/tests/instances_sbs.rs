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
    create_flow_recovery::{empty_server_page, verified_absent},
    http_stub::{Reply, only_request, request_body, with_stub},
    instances::{created_instance, local_plan},
    one_listing_reconcile_window,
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
/// `name`. A rigid full-schema type requires both, which is why creation uses a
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
/// cannot decode, while the body still carries the create-time root.
///
/// Invariant: the identifier and create-time root are read from the body,
/// recorded, deleted, and its absence verified, because an unreadable sibling
/// field does not un-create a billing server whose root is known.
#[rstest]
#[tokio::test]
async fn an_unreadable_create_response_deletes_the_server(
    backend_fixture: ScalewayBackend,
    base_request: InstanceRequest,
) -> Result<()> {
    let unreadable = Reply::new(
        201,
        String::from(
            r#"{"server":{"id":"srv-orphan","state":42,"volumes":{"0":{"id":"vol-orphan-root","volume_type":"l_ssd","boot":true}}}}"#,
        ),
    );
    let deleted = Reply::new(204, String::new());
    let mut replies = vec![unreadable, deleted];
    replies.extend(verified_absent());
    let ledger = super::test_ledger();

    let (result, requests) = with_stub(backend_fixture, replies, async |backend| {
        backend
            .create_instance_stopped(
                &base_request,
                &super::resolved_boot("img-test", &local_plan()),
                &ledger,
            )
            .await
    })
    .await?;

    let error = result.expect_err("an unreadable response must fail the create");
    let ScalewayBackendError::UnreadableCreateResponse(details) = &error else {
        panic!("expected an unreadable-response failure, got {error:?}");
    };
    assert_eq!(details.server_id, "srv-orphan");
    assert_eq!(details.zone, "zone");
    assert!(
        details.teardown_failure.is_none(),
        "the verified delete must leave no teardown failure: {:?}",
        details.teardown_failure
    );
    assert_eq!(
        requests.len(),
        4,
        "delete and absence check follow the create"
    );
    let cleanup = requests.get(1).context("cleanup request missing")?;
    assert!(cleanup.starts_with("DELETE "), "{cleanup}");
    assert!(
        cleanup.contains("srv-orphan"),
        "the cleanup should target the parsed id: {cleanup}"
    );
    assert!(
        ledger
            .find(crate::ownership::ResourceKind::Server, "srv-orphan")
            .is_some(),
        "the recovered server must be recorded before rollback"
    );
    assert_eq!(
        ledger
            .find(
                crate::ownership::ResourceKind::InstanceVolume,
                "vol-orphan-root"
            )
            .map(|entry| entry.disposition),
        Some(crate::ownership::Disposition::Owned),
        "the create-time root must be recorded as owned"
    );
    Ok(())
}

/// Scenario: the create response is not JSON at all.
///
/// Invariant: with no identifier the create is reconciled by its allocation
/// tag, and a listing that finds nothing leaves the outcome unknown so an
/// operator knows to look for it. No blind delete is attempted.
#[rstest]
#[tokio::test]
async fn a_non_json_create_response_stays_unknown(
    mut backend_fixture: ScalewayBackend,
    base_request: InstanceRequest,
) -> Result<()> {
    one_listing_reconcile_window(&mut backend_fixture);
    let unreadable = Reply::new(201, String::from("<html>proxy error</html>"));

    let (result, requests) = with_stub(
        backend_fixture,
        vec![unreadable, empty_server_page()],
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

    let error = result.expect_err("a non-JSON response must fail the create");
    assert!(
        matches!(error, ScalewayBackendError::AllocationOutcomeUnknown { .. }),
        "{error:?}"
    );
    assert_eq!(
        requests.len(),
        2,
        "only the tag listing may follow the create"
    );
    assert!(
        requests
            .get(1)
            .is_some_and(|request| request.starts_with("GET ")),
        "{requests:?}"
    );
    Ok(())
}
