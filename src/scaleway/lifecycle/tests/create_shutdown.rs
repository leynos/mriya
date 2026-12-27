//! Shutdown-wait cases for the user-data rollback.
//!
//! A running server is powered off before deletion, but the provider may
//! report transitional states, offer no stop action, or never reach
//! `stopped`. These cases pin the retry, timeout, refusal, and disappearance
//! outcomes so the rollback cannot delete a server that may still be running.

use std::{sync::Arc, time::Duration};

use anyhow::Result;
use rstest::rstest;

use super::{
    backend_fixture,
    create_fixtures::{
        action_accepted,
        create_reply,
        create_reply_with_actions,
        deleted,
        empty_list,
        instance_list,
        request_with_user_data,
        resolved,
    },
    http_stub::with_stub,
    short_wait_backend,
};
use crate::{
    bench::lifecycle::{LifecycleEvent, RecordingSink},
    scaleway::{ScalewayBackend, ScalewayBackendError},
};

/// Scenario: the provider reports a transitional state before `stopped`.
///
/// Invariant: the rollback polls again after the first non-stopped read and
/// only deletes after `stopped` is observed, so a delete cannot race a
/// shutdown that is still in progress.
#[rstest]
#[tokio::test]
async fn a_stopping_server_is_polled_until_stopped_before_deletion(
    mut backend_fixture: ScalewayBackend,
) -> Result<()> {
    // This case exercises the polling loop, not the timeout branch. A five
    // millisecond budget is too tight when the suite runs on a loaded host,
    // so give the two scripted polls room while keeping the 1 ms interval.
    backend_fixture.wait_timeout = Duration::from_secs(2);
    let replies = vec![
        create_reply("running")?,
        action_accepted(),
        instance_list("stopping"),
        empty_list(),
        instance_list("stopped"),
        empty_list(),
        deleted(),
        empty_list(),
    ];
    let (result, requests) = with_stub(backend_fixture, replies, async |backend| {
        backend
            .create_with_resolved_image(
                &request_with_user_data(),
                &resolved(),
                &super::test_ledger(),
            )
            .await
    })
    .await?;

    assert!(
        matches!(
            result.expect_err("a running server cannot receive user-data"),
            ScalewayBackendError::UserDataFailed { .. }
        ),
        "a completed rollback must return the original failure"
    );
    let [
        create,
        power_off,
        read_stopping,
        read_stopping_tail,
        read_stopped,
        read_stopped_tail,
        delete,
        gone,
    ] = requests.as_slice()
    else {
        panic!("expected eight provider calls, got {}", requests.len());
    };
    assert!(create.starts_with("POST "), "{create}");
    assert!(power_off.starts_with("POST "), "{power_off}");
    assert!(read_stopping.starts_with("GET "), "{read_stopping}");
    assert!(
        read_stopping_tail.starts_with("GET "),
        "{read_stopping_tail}"
    );
    assert!(read_stopped.starts_with("GET "), "{read_stopped}");
    assert!(read_stopped_tail.starts_with("GET "), "{read_stopped_tail}");
    assert!(delete.starts_with("DELETE "), "{delete}");
    assert!(gone.starts_with("GET "), "{gone}");
    Ok(())
}

/// Scenario: the provider never reports `stopped` within the wait budget.
///
/// Invariant: the rollback times out instead of deleting a server that may
/// still be running, and both the user-data failure and the timeout survive.
#[rstest]
#[tokio::test]
async fn a_server_that_never_stops_times_out_without_deleting(
    short_wait_backend: ScalewayBackend,
) -> Result<()> {
    let replies = vec![
        create_reply("running")?,
        action_accepted(),
        instance_list("stopping"),
        empty_list(),
    ];
    let (result, requests) = with_stub(short_wait_backend, replies, async |backend| {
        backend
            .create_with_resolved_image(
                &request_with_user_data(),
                &resolved(),
                &super::test_ledger(),
            )
            .await
    })
    .await?;

    let error = result.expect_err("a server that never stops must fail the rollback");
    let ScalewayBackendError::UserDataRollbackFailed { primary, cleanup } = error else {
        panic!("expected a combined rollback failure, got {error:?}");
    };
    assert!(
        matches!(*primary, ScalewayBackendError::UserDataFailed { .. }),
        "the user-data failure must be preserved: {primary:?}"
    );
    assert!(
        matches!(
            *cleanup,
            ScalewayBackendError::Timeout {
                ref action,
                ref instance_id,
            } if action == "wait_until_stopped" && instance_id == "srv-1"
        ),
        "the shutdown timeout must be preserved: {cleanup:?}"
    );
    assert_eq!(requests.len(), 4, "{requests:?}");
    assert!(
        requests
            .iter()
            .all(|request| !request.starts_with("DELETE ")),
        "a server that never stops must not be deleted: {requests:?}"
    );
    Ok(())
}

/// Scenario: a running server offers no action that can stop it.
///
/// Invariant: the rollback does not delete a running server blindly. Both the
/// original `UserDataFailed` and the refusal to power off are preserved, and
/// no delete is sent.
#[rstest]
#[tokio::test]
async fn a_running_server_without_a_stop_action_is_not_deleted(
    backend_fixture: ScalewayBackend,
) -> Result<()> {
    let replies = vec![create_reply_with_actions("running", &[])?];
    let sink = Arc::new(RecordingSink::default());
    let observed = backend_fixture.with_lifecycle_sink(sink.clone());
    let (result, requests) = with_stub(observed, replies, async |backend| {
        backend
            .create_with_resolved_image(
                &request_with_user_data(),
                &resolved(),
                &super::test_ledger(),
            )
            .await
    })
    .await?;

    let error = result.expect_err("a running server cannot receive user-data");
    let ScalewayBackendError::UserDataRollbackFailed { primary, cleanup } = error else {
        panic!("expected a combined rollback failure, got {error:?}");
    };
    assert!(
        matches!(*primary, ScalewayBackendError::UserDataFailed { .. }),
        "the user-data failure must be preserved: {primary:?}"
    );
    assert_eq!(
        *cleanup,
        ScalewayBackendError::PowerOffNotAllowed {
            instance_id: String::from("srv-1"),
            state: String::from("running"),
        }
    );
    assert_eq!(requests.len(), 1, "{requests:?}");
    assert!(
        requests
            .iter()
            .all(|request| !request.starts_with("DELETE ")),
        "a server that cannot be stopped must not be deleted: {requests:?}"
    );
    assert_eq!(
        sink.events(),
        vec![LifecycleEvent::ResourceCreated {
            provider: String::from("scaleway"),
            resource_id: String::from("srv-1"),
            location: String::from("zone"),
            product: String::from("type"),
        }],
        "a rollback that issues no delete must not report a teardown"
    );
    Ok(())
}

/// Scenario: the server disappears while the shutdown is being confirmed.
///
/// Invariant: a vanished server needs no delete, so the rollback reports the
/// original `UserDataFailed` and sends no further delete request.
#[rstest]
#[tokio::test]
async fn a_server_that_disappears_during_shutdown_is_not_deleted(
    backend_fixture: ScalewayBackend,
) -> Result<()> {
    let replies = vec![
        create_reply("running")?,
        action_accepted(),
        // The shutdown wait finds no server on its first page.
        empty_list(),
    ];
    let (result, requests) = with_stub(backend_fixture, replies, async |backend| {
        backend
            .create_with_resolved_image(
                &request_with_user_data(),
                &resolved(),
                &super::test_ledger(),
            )
            .await
    })
    .await?;

    assert!(
        matches!(
            result.expect_err("a running server cannot receive user-data"),
            ScalewayBackendError::UserDataFailed { .. }
        ),
        "a successful rollback must return the original failure"
    );
    assert_eq!(requests.len(), 3, "{requests:?}");
    assert!(
        requests
            .iter()
            .all(|request| !request.starts_with("DELETE ")),
        "a vanished server must not be deleted: {requests:?}"
    );
    Ok(())
}
