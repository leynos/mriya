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
pub(super) fn local_plan() -> BootVolumePlan {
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
/// server is returned to the caller. Configuring an organization identifier
/// must not add it to the body: the provider accepts precisely one of
/// `project` and `organization`.
#[rstest]
#[case::project_only(None)]
#[case::both_identifiers(Some("org-test"))]
#[tokio::test]
async fn create_instance_stopped_posts_the_accepted_fields(
    backend_fixture: ScalewayBackend,
    mut base_request: InstanceRequest,
    #[case] organisation_id: Option<&str>,
) -> Result<()> {
    base_request.organisation_id = organisation_id.map(str::to_owned);
    let (result, requests) =
        with_stub(backend_fixture, vec![created_instance()], async |backend| {
            backend
                .create_instance_stopped(
                    &base_request,
                    &super::resolved_boot("img-test", &local_plan()),
                    &super::test_ledger(),
                )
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
            "volumes": {
                "0": {
                    "volume_type": "l_ssd",
                    "size": 20_000_000_000u64,
                    "boot": true,
                }
            },
        })
    );
    // The allocation tag is generated per call, so it is asserted by shape:
    // the two identifying tags followed by exactly one correlation tag.
    let tags = body
        .get("tags")
        .and_then(serde_json::Value::as_array)
        .context("creation body has no tags")?;
    assert_eq!(tags.len(), 3, "unexpected tags: {tags:?}");
    assert_eq!(tags[0], "mriya");
    assert_eq!(tags[1], "ephemeral");
    assert!(
        tags[2]
            .as_str()
            .is_some_and(|tag| tag.starts_with("mriya-alloc-")),
        "the allocation tag must be recorded: {tags:?}"
    );
    assert!(
        body.get("organization").is_none(),
        "the provider rejects a create body containing both project and organization: {body}"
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
                .create_instance_stopped(
                    &base_request,
                    &super::resolved_boot("img-test", &local_plan()),
                    &super::test_ledger(),
                )
                .await
        })
        .await?;
    result?;

    let body = request_body(only_request(&requests)?)?;
    // The allocation tag is generated per call, so it is asserted by shape:
    // the two identifying tags followed by exactly one correlation tag.
    let tags = body
        .get("tags")
        .and_then(serde_json::Value::as_array)
        .context("creation body has no tags")?;
    assert_eq!(tags.len(), 3, "unexpected tags: {tags:?}");
    assert_eq!(tags[0], "mriya");
    assert_eq!(tags[1], "ephemeral");
    assert!(
        tags[2]
            .as_str()
            .is_some_and(|tag| tag.starts_with("mriya-alloc-")),
        "the allocation tag must be recorded: {tags:?}"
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
                .create_instance_stopped(
                    &base_request,
                    &super::resolved_boot("img-test", &local_plan()),
                    &super::test_ledger(),
                )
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
    fields.remove("tags");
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
            .create_instance_stopped(
                &base_request,
                &super::resolved_boot("img-test", &local_plan()),
                &super::test_ledger(),
            )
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
