//! Tests through the real instance creation wrapper and a loopback Scaleway
//! API.
//!
//! Creation must reach the substitutable API base rather than the SDK's
//! hard-coded production host, and the body must contain only fields the
//! provider accepts. A hard-coded base, a reintroduced `stopped` flag, or a
//! `cloud_init` payload smuggled into the create body therefore fails here
//! instead of in a live account.

use anyhow::{Context, Result};
use rstest::rstest;

use super::{
    backend_fixture,
    base_request,
    http_stub::{Reply, only_request, request_body, request_url, with_stub},
};
use crate::{
    backend::InstanceRequest,
    boot_volume::{BootVolumePlan, BootVolumeType, CompatibilityDefault},
    scaleway::{ScalewayBackend, ScalewayBackendError},
};

/// A successful creation, reusing the single-server fixture the detach path
/// also decodes.
pub(super) fn created_instance() -> Reply {
    Reply::new(
        201,
        include_str!("fixtures/detach-instance.json").to_owned(),
    )
}

/// A structured provider rejection that does not identify the instance type.
fn rejected() -> Reply {
    Reply::new(
        404,
        String::from(r#"{"type":"denied","message":"no such image"}"#),
    )
}

/// A 20 GB local plan, used wherever a create needs a boot specification.
fn local_plan() -> BootVolumePlan {
    BootVolumePlan::new(
        BootVolumeType::Local,
        20_000_000_000,
        CompatibilityDefault::default(),
    )
}

/// Scenario: creating an instance before its cache volume is attached.
///
/// Invariant: the POST targets the configured zone on the substitutable base
/// and sends only accepted fields, tagged as ephemeral, and the provider's
/// server is returned to the caller.
#[rstest]
#[tokio::test]
async fn create_instance_stopped_posts_the_accepted_fields(
    backend_fixture: ScalewayBackend,
    base_request: InstanceRequest,
) -> Result<()> {
    let (result, requests) =
        with_stub(backend_fixture, vec![created_instance()], async |backend| {
            backend
                .create_instance_stopped(&base_request, "img-test", &local_plan())
                .await
        })
        .await?;
    let server = result?;
    assert_eq!(server.id, "id");
    let request = only_request(&requests)?;
    assert!(request.starts_with("POST "), "{request}");
    assert_eq!(
        request_url(request)?.path(),
        "/instance/v1/zones/zone/servers"
    );
    let body = request_body(request)?;
    let instance_name = body
        .as_object()
        .context("creation body is not an object")?
        .get("name")
        .context("creation body has no name")?;
    assert!(
        instance_name
            .as_str()
            .is_some_and(|name| name.starts_with("mriya-")),
        "unexpected instance name: {instance_name}"
    );
    // The name is random per call, so the remaining payload is compared as a
    // whole. That also proves the optional fields stay absent and that the
    // boot volume is present with exactly the plan's type and size.
    assert_eq!(
        without_name(&body)?,
        serde_json::json!({
            "commercial_type": "type",
            "image": "img-test",
            "project": "proj",
            "routed_ip_enabled": true,
            "dynamic_ip_required": true,
            "tags": ["mriya", "ephemeral"],
            "volumes": {
                "0": {
                    "volume_type": "l_ssd",
                    "size": 20_000_000_000u64,
                    "boot": true,
                }
            },
        })
    );
    assert!(
        body.get("stopped").is_none(),
        "the provider rejects `stopped` on the create body: {body}"
    );
    assert!(
        body.get("cloud_init").is_none(),
        "the provider rejects `cloud_init` on the create body: {body}"
    );
    Ok(())
}

/// Scenario: a request configured with cloud-init reaches the create call.
///
/// Invariant: the create body still carries neither `stopped` nor
/// `cloud_init`; the payload is uploaded by the separate user-data call that
/// the workflow tests cover, never smuggled into the create request.
#[rstest]
#[tokio::test]
async fn create_instance_stopped_keeps_user_data_out_of_the_body(
    backend_fixture: ScalewayBackend,
    mut base_request: InstanceRequest,
) -> Result<()> {
    base_request.cloud_init_user_data = Some(String::from("#cloud-config\npackages: [jq]\n"));

    let (result, requests) =
        with_stub(backend_fixture, vec![created_instance()], async |backend| {
            backend
                .create_instance_stopped(&base_request, "img-test", &local_plan())
                .await
        })
        .await?;
    result?;

    let body = request_body(only_request(&requests)?)?;
    assert!(
        body.get("stopped").is_none(),
        "the provider rejects `stopped` on the create body: {body}"
    );
    assert!(
        body.get("cloud_init").is_none(),
        "the provider rejects `cloud_init` on the create body: {body}"
    );
    Ok(())
}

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
                .create_instance_stopped(&base_request, "img-test", &plan)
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

/// Scenario: the create request must not smuggle the cache volume into the
/// boot entry.
///
/// Invariant: a request carrying a cache volume ID still sends only the boot
/// volume at index `"0"`; the cache is attached later, by the PATCH, and never
/// appears as `size` or `id` of the boot entry.
#[rstest]
#[tokio::test]
async fn create_instance_stopped_keeps_the_cache_volume_out_of_the_boot_entry(
    backend_fixture: ScalewayBackend,
    mut base_request: InstanceRequest,
) -> Result<()> {
    base_request.volume_id = Some(String::from("vol-cache"));
    let (result, requests) =
        with_stub(backend_fixture, vec![created_instance()], async |backend| {
            backend
                .create_instance_stopped(&base_request, "img-test", &local_plan())
                .await
        })
        .await?;
    result?;
    let body = request_body(only_request(&requests)?)?;
    let boot_entry = body
        .pointer("/volumes/0")
        .context("boot entry missing")?
        .as_object()
        .context("boot entry is not an object")?;
    assert!(
        !boot_entry.contains_key("id"),
        "the boot entry must not carry a volume ID: {boot_entry:?}"
    );
    assert!(
        !body.to_string().contains("vol-cache"),
        "the cache volume must not appear in the create body: {body}"
    );
    Ok(())
}

/// Returns the creation payload minus its random `name` field.
fn without_name(body: &serde_json::Value) -> Result<serde_json::Value> {
    let mut fields = body
        .as_object()
        .context("creation body is not an object")?
        .clone();
    fields.remove("name");
    Ok(serde_json::Value::Object(fields))
}

/// Scenario: the provider rejects a creation that is not a type mismatch.
///
/// Invariant: the raw provider message survives as a `Provider` error rather
/// than being misreported as an unavailable instance type.
#[rstest]
#[tokio::test]
async fn create_instance_stopped_preserves_a_provider_rejection(
    backend_fixture: ScalewayBackend,
    base_request: InstanceRequest,
) -> Result<()> {
    let (result, requests) = with_stub(backend_fixture, vec![rejected()], async |backend| {
        backend
            .create_instance_stopped(&base_request, "img-test", &local_plan())
            .await
    })
    .await?;
    let error = result.expect_err("a rejected creation must fail");
    assert!(
        matches!(error, ScalewayBackendError::Rejected { ref message } if message.contains("no such image")),
        "{error:?}"
    );
    assert_eq!(requests.len(), 1);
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
            .create_instance_stopped(&base_request, "img-test", &plan)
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
                .create_instance_stopped(&base_request, "img-test", &local_plan())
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
            .create_instance_stopped(&base_request, "img-test", &local_plan())
            .await
    })
    .await?;

    let error = result.expect_err("a non-JSON response must fail the create");
    let message = error.to_string();
    assert!(message.contains("not cleaned up"), "{message}");
    assert_eq!(requests.len(), 1, "no delete can be aimed without an id");
    Ok(())
}
// weave: run 'weave explain src/scaleway/lifecycle/tests/instances.rs' for per-hunk detail, 'weave check' to verify your resolution
// weave: run 'weave explain src/scaleway/lifecycle/tests/instances.rs' for per-hunk detail, 'weave check' to verify your resolution
// weave: run 'weave explain src/scaleway/lifecycle/tests/instances.rs' for per-hunk detail, 'weave check' to verify your resolution
// weave: run 'weave explain src/scaleway/lifecycle/tests/instances.rs' for per-hunk detail, 'weave check' to verify your resolution
