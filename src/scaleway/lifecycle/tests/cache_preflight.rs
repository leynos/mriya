//! Loopback tests for cache preflight refusals.
//!
//! Every refusal must be typed and must stop before the server POST, so an
//! invalid volume cannot allocate a paid server.

use anyhow::Result;
use rstest::rstest;

use super::{
    backend_fixture,
    base_request,
    http_stub::{Reply, with_stub},
    provision::{
        CACHE_ID,
        at,
        in_use_volume,
        request_with_volume,
        with_project,
        with_size,
        without_references,
    },
};
use crate::{
    backend::InstanceRequest,
    boot_volume::{BootVolumePlan, BootVolumeType, CompatibilityDefault},
    scaleway::{ScalewayBackend, ScalewayBackendError},
};

/// A local root large enough to match the create fixture.
fn local_plan() -> BootVolumePlan {
    BootVolumePlan::new(
        BootVolumeType::Local,
        10_000_000_000,
        CompatibilityDefault::default(),
    )
}

/// One preflight refusal and the reply that provokes it.
#[derive(Clone, Copy)]
enum PreflightCase {
    MissingZone,
    ProjectMismatch,
    BlankProject,
    Legacy,
    Attached,
    Creating,
    TooSmall,
    ReferencesUnknown,
}

impl PreflightCase {
    /// The single reply the preflight lookup receives.
    fn reply(self) -> Reply {
        match self {
            Self::MissingZone => Reply {
                status: 404,
                body: String::from(r#"{"type":"not_found","message":"no such volume"}"#),
            },
            Self::ProjectMismatch => with_project("other-project"),
            Self::BlankProject => with_project(""),
            Self::Legacy => Reply {
                status: 200,
                body: include_str!("fixtures/block-volume-legacy.json").to_owned(),
            },
            Self::Attached => in_use_volume(),
            Self::Creating => Reply {
                status: 200,
                body: include_str!("fixtures/block-volume-creating.json").to_owned(),
            },
            Self::TooSmall => with_size(4_000_000_000),
            Self::ReferencesUnknown => without_references(),
        }
    }

    /// The typed error the preflight must report.
    fn expected(self) -> ScalewayBackendError {
        match self {
            Self::MissingZone => ScalewayBackendError::VolumeNotInZone {
                volume_id: String::from(CACHE_ID),
                zone: String::from("zone"),
            },
            Self::ProjectMismatch => ScalewayBackendError::VolumeProjectMismatch {
                volume_id: String::from(CACHE_ID),
                expected_project_id: String::from("proj"),
                actual_project_id: String::from("other-project"),
            },
            Self::BlankProject => ScalewayBackendError::VolumeProjectMismatch {
                volume_id: String::from(CACHE_ID),
                expected_project_id: String::from("proj"),
                actual_project_id: String::new(),
            },
            Self::Legacy => ScalewayBackendError::VolumeLegacy {
                volume_id: String::from(CACHE_ID),
            },
            Self::Attached => ScalewayBackendError::VolumeAlreadyAttached {
                volume_id: String::from(CACHE_ID),
                references: String::from("instance_server:server-id (attached)"),
                recovery: format!(
                    "detach it with `scw instance server detach-volume server-id=server-id volume-id={CACHE_ID} zone=zone`"
                ),
            },
            Self::Creating => ScalewayBackendError::VolumeUnavailable {
                volume_id: String::from(CACHE_ID),
                status: String::from("creating"),
                guidance: String::from("wait until it is 'available' before using it as a cache"),
            },
            Self::TooSmall => ScalewayBackendError::VolumeSizeUnsupported {
                volume_id: String::from(CACHE_ID),
                size_bytes: 4_000_000_000,
                guidance: String::from(
                    "the contract is 5000000000..=15000000000000 bytes in whole decimal gigabytes; resize or replace the volume",
                ),
            },
            Self::ReferencesUnknown => ScalewayBackendError::VolumeAttachmentUnknown {
                volume_id: String::from(CACHE_ID),
            },
        }
    }
}

/// Scenario: the configured volume fails preflight.
///
/// Invariant: every refusal is typed and no server POST follows, so an invalid
/// volume cannot allocate a paid server.
#[rstest]
#[case::missing_zone(PreflightCase::MissingZone)]
#[case::project_mismatch(PreflightCase::ProjectMismatch)]
#[case::blank_project(PreflightCase::BlankProject)]
#[case::legacy(PreflightCase::Legacy)]
#[case::attached(PreflightCase::Attached)]
#[case::creating(PreflightCase::Creating)]
#[case::too_small(PreflightCase::TooSmall)]
#[case::references_unknown(PreflightCase::ReferencesUnknown)]
#[tokio::test]
async fn create_rejects_before_the_server_post(
    backend_fixture: ScalewayBackend,
    base_request: InstanceRequest,
    #[case] case: PreflightCase,
) -> Result<()> {
    let request = request_with_volume(&base_request);
    let plan = local_plan();
    let (result, requests) = with_stub(backend_fixture, vec![case.reply()], async |backend| {
        backend
            .create_with_plan_and_image(&request, "img-test", &plan)
            .await
    })
    .await?;

    assert_eq!(result.expect_err("preflight must fail"), case.expected());
    assert_eq!(requests.len(), 1);
    assert!(
        at(&requests, 0).starts_with("GET /block/v1/"),
        "{}",
        at(&requests, 0)
    );
    Ok(())
}
