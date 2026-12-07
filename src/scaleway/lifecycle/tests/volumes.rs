//! Attach and create cases through the real volume lifecycle wrappers and a
//! loopback Scaleway API.
//!
//! Each case points the backend at [`StubApi`] and asserts the request the
//! provider would receive, so a hard-coded API base or a wrong index in the
//! attachment payload fails here rather than in a live account. The payload
//! assertions are the contract: index `"0"` keeps the root volume bootable and
//! index `"1"` claims the cache volume without boot. Detach cases live in the
//! sibling `volumes_detach` module.

use anyhow::{Context, Result};
use rstest::rstest;

use super::{
    backend_fixture,
    handle,
    http_stub::{Reply, only_request, request_body, request_url, with_stub},
    volumes_detach::attached_instance,
};
use crate::{
    backend::InstanceHandle,
    boot_volume::{BootVolumeType, RootVolume},
    scaleway::{ScalewayBackend, ScalewayBackendError},
    volume::{VolumeHandle, VolumeRequest},
};

/// A local root volume, the historical case.
fn local_root() -> RootVolume {
    RootVolume {
        id: String::from("vol-root"),
        volume_type: BootVolumeType::Local,
        size_bytes: 10_000_000_000,
    }
}

/// A provider response confirming a volume patch.
pub(super) fn patched() -> Reply { Reply::new(200, String::from("{}")) }

/// A provider response confirming a volume creation.
fn created_volume() -> Reply {
    Reply::new(
        201,
        String::from(r#"{"volume":{"id":"vol-created","zone":"zone"}}"#),
    )
}

/// A structured provider denial shared by the rejection cases.
pub(super) fn rejected() -> Reply {
    Reply::new(
        404,
        String::from(r#"{"type":"denied","message":"no such volume"}"#),
    )
}

/// Scenario: attaching a cache volume to a stopped instance.
///
/// Invariant: the PATCH targets the configured instance and sends the root
/// volume as the bootable entry at index `"0"` and the cache volume,
/// non-bootable, at index `"1"`.
#[rstest]
#[tokio::test]
async fn attach_volume_patches_root_and_cache_indices(
    backend_fixture: ScalewayBackend,
    handle: InstanceHandle,
) -> Result<()> {
    let (result, requests) = with_stub(backend_fixture, vec![patched()], async |backend| {
        backend
            .attach_volume(&handle, "vol-cache", &local_root())
            .await
    })
    .await?;
    result?;
    let request = only_request(&requests)?;
    assert!(request.starts_with("PATCH "), "{request}");
    assert_eq!(
        request_url(request)?.path(),
        "/instance/v1/zones/zone/servers/id"
    );
    assert_eq!(
        request_body(request)?,
        serde_json::json!({
            "volumes": {
                "0": {"id": "vol-root", "boot": true},
                "1": {"id": "vol-cache"},
            }
        })
    );
    Ok(())
}

/// Scenario: attaching a volume when the root identifier is blank.
///
/// Invariant: a blank root fails as `VolumeNotFound` before any request is
/// sent, so a caller cannot patch away an unknown root volume.
#[rstest]
#[tokio::test]
async fn attach_volume_rejects_a_missing_root_volume(
    backend_fixture: ScalewayBackend,
    handle: InstanceHandle,
) -> Result<()> {
    let (result, requests) = with_stub(backend_fixture, vec![], async |backend| {
        backend
            .attach_volume(
                &handle,
                "vol-cache",
                &RootVolume {
                    id: String::from("   "),
                    volume_type: BootVolumeType::Local,
                    size_bytes: 1,
                },
            )
            .await
    })
    .await?;
    let error = result.expect_err("a blank root volume must not be attached");
    assert!(
        matches!(error, ScalewayBackendError::VolumeNotFound { ref volume_id, .. } if volume_id == "0"),
        "{error:?}"
    );
    assert!(requests.is_empty(), "{requests:?}");
    Ok(())
}

/// One rejected volume operation and the error it must report.
///
/// Each row carries the exact provider message the stub returns, so the test
/// proves the message is carried through rather than merely that some error
/// occurred. For example, the attach row expects `VolumeAttachmentFailed`
/// naming `vol-cache` and `id`.
#[derive(Clone, Copy)]
enum Rejection {
    Attach,
    Detach,
    Create,
}

impl Rejection {
    /// Runs the rejected operation against `backend`.
    async fn run(
        self,
        backend: &ScalewayBackend,
        handle: &InstanceHandle,
    ) -> Result<(), ScalewayBackendError> {
        match self {
            Self::Attach => {
                backend
                    .attach_volume(handle, "vol-cache", &local_root())
                    .await
            }
            Self::Detach => backend.detach_volume(handle, "vol-cache").await,
            Self::Create => backend
                .create_volume(
                    &VolumeRequest::new("cache", 10_000_000_000, "zone", "proj"),
                    &super::test_ledger(),
                )
                .await
                .map(drop),
        }
    }

    /// The reply script that reaches this operation's rejection.
    fn script(self) -> Vec<Reply> {
        match self {
            Self::Attach | Self::Create => vec![rejected()],
            // Detaching reads the instance before it patches.
            Self::Detach => vec![attached_instance(), rejected()],
        }
    }

    /// The error this operation must report for the stub's denial.
    fn expected(self) -> ScalewayBackendError {
        match self {
            Self::Attach => ScalewayBackendError::VolumeAttachmentFailed {
                volume_id: String::from("vol-cache"),
                instance_id: String::from("id"),
                status: 404,
                message: rejected().body,
            },
            Self::Detach => ScalewayBackendError::VolumeDetachFailed {
                volume_id: String::from("vol-cache"),
                instance_id: String::from("id"),
                status: 404,
                message: rejected().body,
            },
            Self::Create => ScalewayBackendError::VolumeCreateFailed {
                name: String::from("cache"),
                zone: String::from("zone"),
                message: String::from("create volume returned not found: denied - no such volume"),
            },
        }
    }
}

/// Scenario: the provider rejects an attach, detach, or create request.
///
/// Invariant: each wrapper reports the operation-specific error naming the
/// volume and instance (or name and zone) plus the provider's own message, so
/// an operator can tell which request failed and why.
#[rstest]
#[case::attach(Rejection::Attach)]
#[case::detach(Rejection::Detach)]
#[case::create(Rejection::Create)]
#[tokio::test]
async fn rejected_volume_operations_report_the_operation_error(
    backend_fixture: ScalewayBackend,
    handle: InstanceHandle,
    #[case] rejection: Rejection,
) -> Result<()> {
    let (result, requests) = with_stub(backend_fixture, rejection.script(), async |backend| {
        rejection.run(backend, &handle).await
    })
    .await?;
    let error = result.expect_err("a rejected operation must fail");
    assert_eq!(error, rejection.expected());
    assert_eq!(requests.len(), rejection.script().len());
    Ok(())
}

/// Scenario: creating a Block Storage volume.
///
/// Invariant: the POST carries the requested name, size, project, and tags,
/// and the provider's identifiers come back as the handle. Configuring an
/// organization identifier must not add it to the body: the provider accepts
/// precisely one of `project` and `organization`.
#[rstest]
#[case::project_only(None)]
#[case::both_identifiers(Some("org-test"))]
#[tokio::test]
async fn create_volume_posts_the_request_and_returns_the_handle(
    backend_fixture: ScalewayBackend,
    #[case] organisation_id: Option<&str>,
) -> Result<()> {
    let (result, requests) = with_stub(backend_fixture, vec![created_volume()], async |backend| {
        let wanted = VolumeRequest::new("cache", 10_000_000_000, "zone", "proj")
            .organisation_id(organisation_id.map(str::to_owned));
        backend.create_volume(&wanted, &super::test_ledger()).await
    })
    .await?;
    let volume: VolumeHandle = result?;
    assert_eq!(volume.id, "vol-created");
    assert_eq!(volume.zone, "zone");
    let request = only_request(&requests)?;
    assert!(request.starts_with("POST "), "{request}");
    assert_eq!(
        request_url(request)?.path(),
        "/instance/v1/zones/zone/volumes"
    );
    let body = request_body(request)?;
    let tags = body
        .get("tags")
        .and_then(serde_json::Value::as_array)
        .context("create volume body has no tags")?;
    assert_eq!(tags.len(), 3, "unexpected tags: {tags:?}");
    assert_eq!(tags[0], "mriya");
    assert_eq!(tags[1], "cache");
    assert!(
        tags[2]
            .as_str()
            .is_some_and(|tag| tag.starts_with("mriya-alloc-")),
        "the allocation tag must be recorded: {tags:?}"
    );
    let mut without_tags = body.as_object().context("body is not an object")?.clone();
    without_tags.remove("tags");
    assert_eq!(
        serde_json::Value::Object(without_tags),
        serde_json::json!({
            "name": "cache",
            "size": 10_000_000_000u64,
            "volume_type": "b_ssd",
            "project": "proj",
        })
    );
    assert!(
        body.get("organization").is_none(),
        "the provider rejects a create body containing both project and organization: {body}"
    );
    Ok(())
}
