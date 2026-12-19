//! Loopback tests for volume lookup, readiness polling and deletion.
//!
//! The 404 zone mapping, the terminal `error` status, the timeout and the
//! idempotent delete are all provider contracts; these tests assert the exact
//! requests and error values.

use std::{collections::VecDeque, time::Duration};

use anyhow::Result;
use rstest::rstest;

use super::{
    backend_fixture,
    http_stub::{Reply, only_request, request_url, with_stub},
    volumes::{fixture_state, rejected, state, volume_reply},
};
use crate::{
    scaleway::{
        ScalewayBackend,
        ScalewayBackendError,
        lifecycle::block_volume::{VolumePollSettings, poll_for_volume_status},
    },
    volume::{VolumeHandle, VolumeStatus},
};

/// Scenario: reading a volume.
///
/// Invariant: a success body is the unwrapped `Volume`, and its fields are
/// mapped into the orchestrator-facing state.
#[rstest]
#[tokio::test]
async fn get_volume_parses_the_unwrapped_object(backend_fixture: ScalewayBackend) -> Result<()> {
    let body = include_str!("fixtures/block-volume-in-use.json");
    let (result, requests) =
        with_stub(backend_fixture, vec![volume_reply(body)], async |backend| {
            backend
                .get_volume("zone", "11111111-1111-1111-1111-111111111111")
                .await
        })
        .await?;

    let state = result?;
    assert_eq!(state.status, VolumeStatus::InUse);
    assert_eq!(state.volume_type, "sbs_5k");
    assert_eq!(state.storage_class.as_deref(), Some("sbs"));
    assert_eq!(state.references.as_deref().map(<[_]>::len), Some(1));
    let request = only_request(&requests)?;
    assert_eq!(
        request_url(request)?.path(),
        "/block/v1/zones/zone/volumes/11111111-1111-1111-1111-111111111111"
    );
    assert!(request.contains("x-auth-token: dummy"), "{request}");
    Ok(())
}

/// Scenario: a lookup in the wrong zone.
///
/// Invariant: the 404 becomes `VolumeNotInZone`, whose message states the
/// same-zone requirement and names the zone that was searched.
#[rstest]
#[tokio::test]
async fn get_volume_maps_a_404_to_the_zone_error(backend_fixture: ScalewayBackend) -> Result<()> {
    let (result, _) = with_stub(backend_fixture, vec![rejected()], async |backend| {
        backend
            .get_volume("zone", "11111111-1111-1111-1111-111111111111")
            .await
    })
    .await?;

    let error = result.expect_err("a missing volume must fail");
    assert_eq!(
        error,
        ScalewayBackendError::VolumeNotInZone {
            volume_id: String::from("11111111-1111-1111-1111-111111111111"),
            zone: String::from("zone"),
        }
    );
    let message = error.to_string();
    assert!(message.contains("same Availability Zone"));
    // A 404 is also what a legacy b_ssd volume can produce, so the refusal
    // must name that possibility and point at the migration guide.
    assert!(message.contains("legacy b_ssd volume"));
    assert!(message.contains("docs/cache-volume-migration.md"));
    Ok(())
}

/// Scenario: creation reports `creating` before `available`.
///
/// Invariant: the poller keeps reading until the expected status appears and
/// returns that final state.
#[rstest]
#[tokio::test(start_paused = true)]
async fn wait_for_volume_status_returns_the_expected_state() -> Result<()> {
    let mut observations = VecDeque::from(vec![state("creating"), state("available")]);
    let result = poll_for_volume_status(
        "11111111-1111-1111-1111-111111111111",
        &VolumeStatus::Available,
        VolumePollSettings {
            poll_interval: Duration::from_millis(1),
            wait_timeout: Duration::from_secs(60),
            reporter: None,
        },
        || {
            let next = observations
                .pop_front()
                .expect("polling exceeded the scripted states");
            async move { Ok(next) }
        },
    )
    .await;

    assert_eq!(result?.status, VolumeStatus::Available);
    Ok(())
}

/// Scenario: the volume enters the provider's `error` state.
///
/// Invariant: polling fails immediately instead of waiting for the deadline.
#[rstest]
#[tokio::test]
async fn wait_for_volume_status_fails_on_the_error_state() -> Result<()> {
    let mut observations = VecDeque::from(vec![state("creating"), state("error")]);
    let result = poll_for_volume_status(
        "11111111-1111-1111-1111-111111111111",
        &VolumeStatus::Available,
        VolumePollSettings {
            poll_interval: Duration::from_millis(1),
            wait_timeout: Duration::from_secs(60),
            reporter: None,
        },
        || {
            let next = observations
                .pop_front()
                .expect("polling exceeded the scripted states");
            async move { Ok(next) }
        },
    )
    .await;

    assert_eq!(
        result.expect_err("an error status must fail"),
        ScalewayBackendError::VolumeUnavailable {
            volume_id: String::from("11111111-1111-1111-1111-111111111111"),
            status: String::from("error"),
            guidance: String::from("inspect the provider failure before retrying"),
        }
    );
    Ok(())
}

/// Scenario: the volume never reaches the expected status.
///
/// Invariant: the deadline produces a typed timeout naming the expected and
/// last observed statuses.
#[rstest]
#[tokio::test(start_paused = true)]
async fn wait_for_volume_status_reports_a_timeout() -> Result<()> {
    let result = poll_for_volume_status(
        "11111111-1111-1111-1111-111111111111",
        &VolumeStatus::Available,
        VolumePollSettings {
            poll_interval: Duration::from_millis(1),
            wait_timeout: Duration::from_millis(5),
            reporter: None,
        },
        || async { Ok(state("creating")) },
    )
    .await;

    assert_eq!(
        result.expect_err("an unreachable status must time out"),
        ScalewayBackendError::VolumeStatusTimeout {
            volume_id: String::from("11111111-1111-1111-1111-111111111111"),
            expected: String::from("available"),
            last_status: String::from("creating"),
        }
    );
    Ok(())
}

/// Scenario: a read becomes ready at the exact instant the deadline expires.
///
/// Invariant: Tokio polls the inner future before its timeout timer, so a
/// status that arrives at the deadline must still produce the timeout with the
/// last status observed before the budget ran out.
#[rstest]
#[tokio::test(start_paused = true)]
async fn wait_for_volume_status_does_not_accept_a_status_at_the_deadline() -> Result<()> {
    let mut calls = 0_u32;
    let result = poll_for_volume_status(
        "11111111-1111-1111-1111-111111111111",
        &VolumeStatus::Available,
        VolumePollSettings {
            poll_interval: Duration::from_millis(1),
            wait_timeout: Duration::from_millis(10),
            reporter: None,
        },
        || {
            calls += 1;
            let first = calls == 1;
            async move {
                if first {
                    Ok(state("creating"))
                } else {
                    tokio::time::sleep(Duration::from_millis(9)).await;
                    Ok(state("available"))
                }
            }
        },
    )
    .await;

    assert_eq!(
        result.expect_err("a status at the deadline must time out"),
        ScalewayBackendError::VolumeStatusTimeout {
            volume_id: String::from("11111111-1111-1111-1111-111111111111"),
            expected: String::from("available"),
            last_status: String::from("creating"),
        }
    );
    Ok(())
}

/// Scenario: the poller reports each attempt and flags state transitions.
///
/// Invariant: every completed read is reported with the attempt number and
/// expected status, and transitions are marked only when the status changes.
#[rstest]
#[tokio::test(start_paused = true)]
async fn wait_for_volume_status_reports_poll_attempts() -> Result<()> {
    use std::sync::Arc;

    use crate::{
        provisioning::{ProvisioningReporter, VolumeStatusPoll},
        test_support::{RecordingReporter, ReportEvent},
    };

    let reporter = RecordingReporter::new();
    let mut observations = VecDeque::from(vec![
        state("creating"),
        state("creating"),
        state("available"),
    ]);
    let result = poll_for_volume_status(
        "11111111-1111-1111-1111-111111111111",
        &VolumeStatus::Available,
        VolumePollSettings {
            poll_interval: Duration::from_millis(1),
            wait_timeout: Duration::from_secs(60),
            reporter: Some(Arc::new(reporter.clone()) as Arc<dyn ProvisioningReporter>),
        },
        || {
            let next = observations
                .pop_front()
                .expect("polling exceeded the scripted states");
            async move { Ok(next) }
        },
    )
    .await;

    result?;
    let polls: Vec<VolumeStatusPoll> = reporter
        .events()
        .into_iter()
        .filter_map(|event| match event {
            ReportEvent::VolumeStatusPoll(poll) => Some(poll),
            _ => None,
        })
        .collect();
    assert_eq!(polls.len(), 3, "one event per completed read: {polls:?}");
    assert_eq!(
        polls
            .iter()
            .map(|poll| (poll.attempt, poll.observed.as_str(), poll.is_transition))
            .collect::<Vec<_>>(),
        vec![
            (1, "creating", true),
            (2, "creating", false),
            (3, "available", true)
        ]
    );
    assert!(
        polls.iter().all(|poll| poll.expected == "available"
            && poll.volume_id == "11111111-1111-1111-1111-111111111111"),
        "each event names the volume and expected status: {polls:?}"
    );
    Ok(())
}

/// Scenario: deleting an owned volume.
///
/// Invariant: a 204 and a 404 both count as success, so a retried teardown is
/// idempotent; any other rejection names the volume.
#[rstest]
#[case::deleted(204, "")]
#[case::already_gone(404, r#"{"type":"not_found","message":"gone"}"#)]
#[tokio::test]
async fn delete_volume_accepts_success_and_not_found(
    backend_fixture: ScalewayBackend,
    #[case] status: u16,
    #[case] body: &str,
) -> Result<()> {
    let handle = VolumeHandle {
        id: String::from("11111111-1111-1111-1111-111111111111"),
        zone: String::from("zone"),
    };
    let reply = Reply::new(status, body.to_owned());
    let (result, requests) = with_stub(backend_fixture, vec![reply], async |backend| {
        backend.delete_volume(&handle).await
    })
    .await?;

    result?;
    let request = only_request(&requests)?;
    assert!(request.starts_with("DELETE "), "{request}");
    assert_eq!(
        request_url(request)?.path(),
        "/block/v1/zones/zone/volumes/11111111-1111-1111-1111-111111111111"
    );
    Ok(())
}

/// Scenario: the provider rejects a deletion.
///
/// Invariant: the failure carries the HTTP status and the provider's message
/// so an operator can tell an attached volume from a permission problem.
#[rstest]
#[tokio::test]
async fn delete_volume_reports_a_rejection(backend_fixture: ScalewayBackend) -> Result<()> {
    let handle = VolumeHandle {
        id: String::from("11111111-1111-1111-1111-111111111111"),
        zone: String::from("zone"),
    };
    let reply = Reply::new(400, String::from(r#"{"message":"volume is in use"}"#));
    let (result, _) = with_stub(backend_fixture, vec![reply], async |backend| {
        backend.delete_volume(&handle).await
    })
    .await?;

    assert_eq!(
        result.expect_err("a rejected delete must fail"),
        ScalewayBackendError::VolumeDeleteFailed {
            volume_id: String::from("11111111-1111-1111-1111-111111111111"),
            message: String::from(
                r#"volume deletion returned 400 Bad Request: {"message":"volume is in use"}"#,
            ),
        }
    );
    Ok(())
}

/// Scenario: classifying a legacy volume fixture.
///
/// Invariant: the Block Storage `b_ssd` type and `bssd` class are both
/// recognized, so preflight can refuse the volume before any server exists.
#[rstest]
fn legacy_fixture_is_classified_as_legacy() -> Result<()> {
    let state = fixture_state(include_str!("fixtures/block-volume-legacy.json"))?;
    anyhow::ensure!(
        state.is_legacy(),
        "legacy fixture was not classified as legacy"
    );
    anyhow::ensure!(
        state.status == VolumeStatus::Available,
        "legacy fixture should be available, got {}",
        state.status
    );
    Ok(())
}
