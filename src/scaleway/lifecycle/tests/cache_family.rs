//! Cache-family resolution before a cache volume is recorded or attached.
//!
//! The root's family is what the server requires, not proof of the family that
//! owns the cache. These cases pin the refusal to guess: an unprovable family,
//! or one that contradicts the root, must fail before the PATCH and must leave
//! no retention record behind for cleanup to verify through the wrong API.

use anyhow::{Context, Result};
use rstest::rstest;

use super::{
    backend_fixture,
    handle,
    http_stub::{Reply, with_stub},
};
use crate::{
    backend::InstanceRequest,
    boot_volume::{BootVolumePlan, BootVolumeType, CompatibilityDefault},
    ownership::{ResourceKind, StorageFamily},
    scaleway::{
        ScalewayBackend,
        ScalewayBackendError,
        lifecycle::{CreatedInstance, CreatedServer, cache_family::resolve_cache_family},
    },
};

/// A create request carrying the cache the cases resolve.
fn request_with_cache() -> InstanceRequest {
    InstanceRequest::builder()
        .image_label("image")
        .instance_type("type")
        .zone("zone")
        .project_id("proj")
        .architecture("x86_64")
        .volume_id(Some(String::from("vol-cache")))
        .build()
        .expect("a complete request should build")
}

/// A stopped server with a local root the plan verifies without a provider
/// read.
fn stopped_local_server() -> Result<CreatedServer> {
    serde_json::from_value(serde_json::json!({
        "id": "srv-1",
        "state": "stopped",
        "allowed_actions": ["poweron"],
        "volumes": {
            "0": {
                "id": "vol-root",
                "size": 20_000_000_000_u64,
                "volume_type": "l_ssd",
                "boot": true,
            }
        }
    }))
    .context("the local-server fixture should decode")
}

/// The 20 GB local plan that fixture's root matches.
fn local_plan() -> BootVolumePlan {
    BootVolumePlan::new(
        BootVolumeType::Local,
        20_000_000_000,
        CompatibilityDefault::default(),
    )
}

/// The Instances API direct miss and the empty pages of both provider types.
fn instance_cache_absent() -> Vec<Reply> {
    vec![
        Reply::new(404, String::from("gone")),
        Reply::new(200, String::from(r#"{"volumes":[]}"#)),
        Reply::new(200, String::from(r#"{"volumes":[]}"#)),
    ]
}

/// The Block Storage direct miss and the empty listing page that confirms it.
fn block_cache_absent() -> Vec<Reply> {
    vec![
        Reply::new(404, String::from("gone")),
        Reply::new(200, String::from(r#"{"volumes":[]}"#)),
    ]
}

/// The outcome of finishing a create whose cache cannot be placed.
type FinishResult =
    Result<crate::backend::InstanceHandle, Box<crate::scaleway::lifecycle::CreateFailure>>;

/// Runs `finish_created_server` over `replies` and returns the result and the
/// ledger the cache would have been recorded in.
async fn finish_cache_attach(
    backend: ScalewayBackend,
    replies: Vec<Reply>,
) -> Result<(FinishResult, crate::ownership::ResourceLedger, Vec<String>)> {
    let ledger = super::test_ledger();
    let request = request_with_cache();
    let server = stopped_local_server()?;
    let plan = local_plan();
    let (outcome, requests) = with_stub(backend, replies, async |stubbed| {
        let result: FinishResult = stubbed
            .finish_created_server(
                CreatedInstance {
                    request: &request,
                    server: &server,
                    plan: &plan,
                    handle: handle(),
                },
                &ledger,
            )
            .await;
        Ok::<FinishResult, ScalewayBackendError>(result)
    })
    .await?;
    let result = outcome.expect("finish_created_server reports failure as its value");
    Ok((result, ledger, requests))
}

/// Scenario: neither API knows the configured cache identifier.
///
/// Invariant: the attach fails before the PATCH, no retention record is made,
/// and the error names the missing volume.
#[rstest]
#[tokio::test]
async fn an_unprovable_cache_family_is_rejected_before_the_patch(
    backend_fixture: ScalewayBackend,
) -> Result<()> {
    let mut replies = instance_cache_absent();
    replies.extend(block_cache_absent());

    let (result, ledger, requests) = finish_cache_attach(backend_fixture, replies).await?;
    let failure = result.expect_err("a cache no API can place must not be attached");

    assert!(
        matches!(
            &failure.error,
            ScalewayBackendError::VolumeNotFound { volume_id, .. }
                if volume_id.as_str() == "vol-cache"
        ),
        "{:?}",
        failure.error
    );
    assert!(
        !requests.iter().any(|request| request.starts_with("PATCH ")),
        "no attachment may be attempted: {requests:?}"
    );
    assert_no_cache_record(&ledger);
    Ok(())
}

/// Scenario: the Instances and Block Storage APIs both report the identifier.
///
/// Invariant: the family cannot be proven, so the attach fails before the PATCH
/// and records nothing.
#[rstest]
#[tokio::test]
async fn an_ambiguous_cache_family_is_rejected_before_the_patch(
    backend_fixture: ScalewayBackend,
) -> Result<()> {
    let replies = vec![
        Reply::new(
            200,
            String::from(r#"{"volume":{"id":"vol-cache","volume_type":"b_ssd","zone":"zone"}}"#),
        ),
        Reply::new(
            200,
            String::from(
                r#"{"id":"vol-cache","status":"available","zone":"zone","project_id":"proj"}"#,
            ),
        ),
    ];

    let (result, ledger, requests) = finish_cache_attach(backend_fixture, replies).await?;
    let failure = result.expect_err("a cache in both API families cannot be placed");

    assert!(
        matches!(
            &failure.error,
            ScalewayBackendError::Provider { message }
                if message.contains("both the Instances and Block Storage")
        ),
        "{:?}",
        failure.error
    );
    assert!(
        !requests.iter().any(|request| request.starts_with("PATCH ")),
        "no attachment may be attempted: {requests:?}"
    );
    assert_no_cache_record(&ledger);
    Ok(())
}

/// Scenario: the provider rejects or loses the attachment PATCH.
///
/// Invariant: a 4xx proves the PATCH did not apply, so the server stays
/// deletable and no uncertainty remains; a 5xx leaves the outcome unknown, so
/// the server is kept and the ledger records the cache whose attachment may
/// still commit.
#[rstest]
#[case(400, false, None)]
#[case(500, true, Some("vol-cache"))]
#[tokio::test]
async fn an_attachment_failure_marks_uncertainty_only_when_the_outcome_is_unknown(
    backend_fixture: ScalewayBackend,
    #[case] status: u16,
    #[case] expected_keep_server: bool,
    #[case] expected_uncertain: Option<&str>,
) -> Result<()> {
    let mut replies = vec![Reply::new(
        200,
        String::from(r#"{"volume":{"id":"vol-cache","volume_type":"l_ssd","zone":"zone"}}"#),
    )];
    replies.extend(block_cache_absent());
    replies.push(Reply::new(
        status,
        String::from(r#"{"message":"rejected"}"#),
    ));

    let (result, ledger, requests) = finish_cache_attach(backend_fixture, replies).await?;
    let failure = result.expect_err("a failed attachment must fail the create");

    assert_eq!(
        failure.keep_server, expected_keep_server,
        "the server retention must match whether the PATCH could have applied"
    );
    assert_eq!(
        ledger.attachment_uncertain().as_deref(),
        expected_uncertain,
        "the uncertainty marker must survive only an unknown outcome"
    );
    assert!(
        requests.iter().any(|request| request.starts_with("PATCH ")),
        "the attachment PATCH must have been sent: {requests:?}"
    );
    Ok(())
}

/// Scenario: the Instances API also lists an SBS cache the Block API reports.
///
/// Invariant: the Instances row's `sbs_volume` type agrees with the Block
/// Storage read, so the family resolves to Block instead of being refused as
/// ambiguous.
#[rstest]
#[tokio::test]
async fn an_sbs_cache_reported_by_both_apis_resolves_to_block(
    backend_fixture: ScalewayBackend,
) -> Result<()> {
    let replies = vec![
        Reply::new(
            200,
            String::from(
                r#"{"volume":{"id":"vol-cache","volume_type":"sbs_volume","zone":"zone"}}"#,
            ),
        ),
        Reply::new(
            200,
            String::from(
                r#"{"id":"vol-cache","status":"available","zone":"zone","project_id":"proj"}"#,
            ),
        ),
    ];

    let (result, requests) = with_stub(backend_fixture, replies, async |backend| {
        resolve_cache_family(backend, "vol-cache", "zone", "proj").await
    })
    .await?;

    assert_eq!(result?, StorageFamily::Block);
    assert_eq!(requests.len(), 2);
    Ok(())
}

/// Scenario: the cache is a Block Storage volume while the root is local.
///
/// Invariant: the solver refuses before the PATCH and records nothing, because
/// the server cannot accept the cache and its retention would name the wrong
/// API.
#[rstest]
#[tokio::test]
async fn a_cache_family_contradicting_the_root_is_rejected_before_the_patch(
    backend_fixture: ScalewayBackend,
) -> Result<()> {
    let mut replies = instance_cache_absent();
    replies.push(Reply::new(
        200,
        String::from(
            r#"{"id":"vol-cache","status":"available","zone":"zone","project_id":"proj"}"#,
        ),
    ));

    let (result, ledger, requests) = finish_cache_attach(backend_fixture, replies).await?;
    let failure = result.expect_err("a cache from the other family must be refused");

    assert!(
        matches!(
            &failure.error,
            ScalewayBackendError::Validation(message)
                if message.contains("Block Storage") && message.contains("Instances API")
        ),
        "{:?}",
        failure.error
    );
    assert!(
        !requests.iter().any(|request| request.starts_with("PATCH ")),
        "no attachment may be attempted: {requests:?}"
    );
    assert_no_cache_record(&ledger);
    Ok(())
}

/// Asserts the cache was not recorded under either volume kind.
fn assert_no_cache_record(ledger: &crate::ownership::ResourceLedger) {
    assert!(
        ledger
            .find(ResourceKind::InstanceVolume, "vol-cache")
            .is_none(),
        "an unproven cache must not be recorded as an Instances volume"
    );
    assert!(
        ledger
            .find(ResourceKind::BlockVolume, "vol-cache")
            .is_none(),
        "an unproven cache must not be recorded as a Block Storage volume"
    );
}

/// Scenario: a stop is recorded after the cache family was discovered.
///
/// Invariant: the attach returns without recording the cache or sending the
/// PATCH, so a stopped create cannot mutate the provider after the signal.
#[rstest]
#[tokio::test]
async fn a_stop_after_family_discovery_skips_recording_and_attach(
    backend_fixture: ScalewayBackend,
) -> Result<()> {
    let control = crate::run_control::RunControl::new();
    let stop_target = control.clone();
    let observer = std::sync::Arc::new(move |_request: &str| {
        let _recorded = stop_target.request_stop(crate::run_control::StopReason::Terminated);
    });
    let mut replies = vec![Reply::new(
        200,
        String::from(r#"{"volume":{"id":"vol-cache","volume_type":"l_ssd","zone":"zone"}}"#),
    )];
    replies.extend(block_cache_absent());
    let stub = super::http_stub::StubApi::start_observed(replies, Some(observer)).await?;
    let mut backend = backend_fixture.with_run_control(control);
    backend.instance_api_base.clone_from(&stub.base_url);
    backend.block_api_base.clone_from(&stub.block_base_url);
    let ledger = super::test_ledger();
    let request = request_with_cache();
    let server = stopped_local_server()?;
    let plan = local_plan();

    let result: FinishResult = backend
        .finish_created_server(
            CreatedInstance {
                request: &request,
                server: &server,
                plan: &plan,
                handle: handle(),
            },
            &ledger,
        )
        .await;
    let requests = stub.finish().await?;

    result.expect("a stopped cache attach reports no failure");
    assert!(
        requests
            .iter()
            .all(|line| !(line.starts_with("PATCH ") && line.contains("vol-cache"))),
        "a stopped attach must not send the cache PATCH: {requests:?}"
    );
    assert_no_cache_record(&ledger);
    Ok(())
}
