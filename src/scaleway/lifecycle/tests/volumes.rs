//! Tests through the real Block Storage volume wrappers and a loopback API.
//!
//! Each case points the backend at [`StubApi`] and asserts the request the
//! provider would receive. The payload assertions are the contract: creation
//! names the project, the IOPS tier and a decimal byte size, never a retired
//! `volume_type`; the tier gate suppresses the POST when the zone lacks the
//! tier; and every request authenticates.

use anyhow::{Context, Result};
use rstest::rstest;

use super::{
    backend_fixture,
    http_stub::{Reply, request_body, request_url, with_stub},
};
use crate::{
    scaleway::{ScalewayBackend, ScalewayBackendError},
    volume::{
        VolumeHandle,
        VolumeRequest,
        VolumeRequestError,
        VolumeState,
        VolumeStatus,
        VolumeTier,
    },
};

/// A provider reply carrying a volume fixture.
pub(super) fn volume_reply(fixture: &str) -> Reply {
    Reply {
        status: 200,
        body: fixture.to_owned(),
    }
}

/// The zone's volume-type listing, including both SBS tiers.
pub(super) fn volume_types() -> Reply { volume_reply(include_str!("fixtures/volume-types.json")) }

/// A zone listing that offers only the 5K tier.
pub(super) fn volume_types_5k_only() -> Reply {
    volume_reply(include_str!("fixtures/volume-types-5k-only.json"))
}

/// A successful create response for a volume in the fixture zone.
pub(super) fn created_volume() -> Reply {
    volume_reply(include_str!("fixtures/block-volume-available.json"))
}

/// A structured provider denial shared by the rejection cases.
pub(super) fn rejected() -> Reply {
    Reply {
        status: 404,
        body: String::from(r#"{"type":"not_found","message":"no such volume"}"#),
    }
}

/// Builds a volume state directly for the polling-loop cases.
pub(super) fn state(status: &str) -> VolumeState {
    VolumeState {
        id: String::from("11111111-1111-1111-1111-111111111111"),
        zone: String::from("zone"),
        project_id: String::from("proj"),
        status: VolumeStatus::from_provider(status),
        volume_type: String::from("sbs_5k"),
        storage_class: Some(String::from("sbs")),
        size_bytes: 20_000_000_000,
        references: Vec::new(),
    }
}

/// Parses one fixture into the orchestrator-facing volume state.
pub(super) fn fixture_state(fixture: &str) -> Result<VolumeState> {
    let volume: crate::scaleway::types::SbsVolume =
        serde_json::from_str(fixture).context("volume fixture is not JSON")?;
    Ok(volume.into_state())
}

/// Scenario: creating a Block Storage volume.
///
/// Invariant: the tier gate reads the zone's volume types, then the POST
/// carries the name, project, IOPS and decimal size with the cache tags, and
/// never the retired `volume_type` field.
#[rstest]
#[tokio::test]
async fn create_volume_gates_on_the_tier_then_posts_the_sbs_body(
    backend_fixture: ScalewayBackend,
) -> Result<()> {
    let (result, requests) = with_stub(
        backend_fixture,
        vec![volume_types(), created_volume()],
        async |backend| {
            let request = VolumeRequest::new("cache", 20_000_000_000, "zone", "proj")
                .with_tier(VolumeTier::Sbs15k);
            backend.create_volume(&request).await
        },
    )
    .await?;

    let handle: VolumeHandle = result?;
    assert_eq!(handle.id, "11111111-1111-1111-1111-111111111111");
    assert_eq!(handle.zone, "zone");

    let listing = requests.first().context("tier listing missing")?;
    assert!(listing.starts_with("GET "), "{listing}");
    assert_eq!(
        request_url(listing)?.path(),
        "/block/v1/zones/zone/volume-types"
    );

    let create = requests.get(1).context("create request missing")?;
    assert!(create.starts_with("POST "), "{create}");
    assert_eq!(request_url(create)?.path(), "/block/v1/zones/zone/volumes");
    assert!(
        create.contains("x-auth-token: dummy"),
        "create must carry the configured token: {create}"
    );
    let body = request_body(create)?;
    assert_eq!(
        body.get("name").and_then(|value| value.as_str()),
        Some("cache")
    );
    assert_eq!(
        body.get("project_id").and_then(|value| value.as_str()),
        Some("proj")
    );
    assert_eq!(
        body.get("perf_iops").and_then(serde_json::Value::as_u64),
        Some(15_000)
    );
    assert_eq!(
        body.get("from_empty")
            .and_then(|value| value.get("size"))
            .and_then(serde_json::Value::as_u64),
        Some(20_000_000_000)
    );
    let tags = body
        .get("tags")
        .and_then(|value| value.as_array())
        .context("tags should be an array")?;
    assert_eq!(tags.len(), 3, "cache tags plus the attempt tag: {tags:?}");
    assert_eq!(tags.first().and_then(|tag| tag.as_str()), Some("mriya"));
    assert_eq!(tags.get(1).and_then(|tag| tag.as_str()), Some("cache"));
    let attempt = tags
        .get(2)
        .and_then(|tag| tag.as_str())
        .context("attempt tag missing")?;
    assert!(
        attempt.starts_with("mriya-init-"),
        "attempt tag should identify one request: {attempt}"
    );
    Ok(())
}

/// Scenario: the zone does not stock the requested tier.
///
/// Invariant: the create stops after the listing and sends no POST, so an
/// unsupported tier cannot allocate a volume.
#[rstest]
#[tokio::test]
async fn create_volume_rejects_a_tier_absent_from_the_zone(
    backend_fixture: ScalewayBackend,
) -> Result<()> {
    let (result, requests) = with_stub(
        backend_fixture,
        vec![volume_types_5k_only()],
        async |backend| {
            let request = VolumeRequest::new("cache", 20_000_000_000, "zone", "proj")
                .with_tier(VolumeTier::Sbs15k);
            backend.create_volume(&request).await
        },
    )
    .await?;

    let error = result.expect_err("an unavailable tier must not create a volume");
    assert_eq!(
        error,
        ScalewayBackendError::VolumeTierUnavailable {
            tier: VolumeTier::Sbs15k,
            zone: String::from("zone"),
        }
    );
    assert_eq!(requests.len(), 1, "no POST may follow a failed gate");
    Ok(())
}

/// Scenario: the provider rejects a create.
///
/// Invariant: the error names the volume and zone and carries the provider's
/// own message.
#[rstest]
#[tokio::test]
async fn create_volume_reports_the_provider_rejection(
    backend_fixture: ScalewayBackend,
) -> Result<()> {
    let (result, _) = with_stub(
        backend_fixture,
        vec![volume_types(), rejected()],
        async |backend| {
            backend
                .create_volume(&VolumeRequest::new("cache", 20_000_000_000, "zone", "proj"))
                .await
        },
    )
    .await?;

    assert_eq!(
        result.expect_err("a rejected create must fail"),
        ScalewayBackendError::VolumeCreateFailed {
            name: String::from("cache"),
            zone: String::from("zone"),
            message: rejected().body,
        }
    );
    Ok(())
}

/// Scenario: a request below the provider minimum.
///
/// Invariant: validation runs before the tier gate, so no request is sent.
#[rstest]
#[tokio::test]
async fn create_volume_rejects_a_size_below_the_minimum(
    backend_fixture: ScalewayBackend,
) -> Result<()> {
    let (result, requests) = with_stub(backend_fixture, vec![], async |backend| {
        backend
            .create_volume(&VolumeRequest::new("cache", 1_000_000_000, "zone", "proj"))
            .await
    })
    .await?;

    assert!(matches!(
        result.expect_err("an undersized volume must fail"),
        ScalewayBackendError::VolumeRequest(VolumeRequestError::SizeTooSmall { .. })
    ));
    assert!(requests.is_empty(), "{requests:?}");
    Ok(())
}

/// Extracts the attempt tag from a captured create request.
fn attempt_tag(create: &str) -> Result<String> {
    let body = request_body(create)?;
    body.get("tags")
        .and_then(|value| value.as_array())
        .and_then(|tags| tags.last())
        .and_then(|tag| tag.as_str())
        .map(str::to_owned)
        .with_context(|| format!("create body has no attempt tag: {body}"))
}

/// A listing that contains the fixture volume.
fn listing_with_the_volume() -> Reply {
    let fixture = include_str!("fixtures/block-volume-available.json");
    volume_reply(&format!("{{\"volumes\":[{fixture}],\"total_count\":1}}"))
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
    let (result, requests) = with_stub(
        backend_fixture,
        vec![
            volume_types(),
            Reply {
                status: 200,
                body: String::from("not a volume"),
            },
            listing_with_the_volume(),
            Reply {
                status: 204,
                body: String::new(),
            },
        ],
        async |backend| {
            backend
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
    let listing = requests.get(2).context("reconciliation listing missing")?;
    assert!(listing.starts_with("GET "), "{listing}");
    let url = request_url(listing)?;
    assert_eq!(url.path(), "/block/v1/zones/zone/volumes");
    assert!(
        url.query_pairs()
            .any(|(key, value)| key == "tags" && value == tag),
        "listing should filter by {tag}: {listing}"
    );

    let delete = requests.get(3).context("delete request missing")?;
    assert!(delete.starts_with("DELETE "), "{delete}");
    assert_eq!(
        request_url(delete)?.path(),
        "/block/v1/zones/zone/volumes/11111111-1111-1111-1111-111111111111"
    );
    Ok(())
}

/// Scenario: the create request returns a server error.
///
/// Invariant: a 5xx may still have created the volume, so it takes the same
/// reconciliation route as a lost response.
#[rstest]
#[tokio::test]
async fn create_volume_reconciles_a_server_error(backend_fixture: ScalewayBackend) -> Result<()> {
    let (result, requests) = with_stub(
        backend_fixture,
        vec![
            volume_types(),
            Reply {
                status: 500,
                body: String::from("{}"),
            },
            listing_with_the_volume(),
            Reply {
                status: 204,
                body: String::new(),
            },
        ],
        async |backend| {
            backend
                .create_volume(&VolumeRequest::new("cache", 20_000_000_000, "zone", "proj"))
                .await
        },
    )
    .await?;

    let error = result.expect_err("a server error must fail");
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
    let (result, requests) = with_stub(
        backend_fixture,
        vec![
            volume_types(),
            Reply {
                status: 200,
                body: String::from("not a volume"),
            },
            Reply {
                status: 500,
                body: String::from("{}"),
            },
        ],
        async |backend| {
            backend
                .create_volume(&VolumeRequest::new("cache", 20_000_000_000, "zone", "proj"))
                .await
        },
    )
    .await?;

    let create = requests.get(1).context("create request missing")?;
    let tag = attempt_tag(create)?;
    let error = result
        .expect_err("an unverifiable reconciliation must fail")
        .to_string();
    assert!(error.contains(&tag), "{error}");
    assert!(error.contains("named cache"), "{error}");
    Ok(())
}
