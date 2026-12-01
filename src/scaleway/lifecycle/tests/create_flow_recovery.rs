//! Create-response recovery cases for an interrupted or ambiguous response.
//!
//! These share the create-flow script but cover the body-read and identity
//! failures that a whole-body parse would mishandle.

use std::sync::Arc;

use anyhow::{Context, Result};
use rstest::rstest;

use super::{
    backend_fixture,
    create_flow::{
        catalogue_reply,
        delete_reply,
        empty_image_page,
        image_page,
        run_create,
        truncated_create_response,
    },
    http_stub::{Reply, request_url},
};
use crate::{
    bench::lifecycle::{LifecycleEvent, RecordingSink},
    scaleway::{ScalewayBackend, ScalewayBackendError},
};

/// Scenario: the HTTP body read fails after the identifier arrived.
///
/// Invariant: the bytes received before the failure still name the server, so
/// the DELETE targets it and the error carries it. A whole-body read would
/// discard those bytes and lose the only record of a billing server.
#[rstest]
#[tokio::test]
async fn an_interrupted_body_still_cleans_up_the_named_server(
    backend_fixture: ScalewayBackend,
) -> Result<()> {
    let sink = Arc::new(RecordingSink::default());
    let replies = vec![
        catalogue_reply(),
        image_page(),
        empty_image_page(),
        truncated_create_response().interrupted(16),
        delete_reply(204),
    ];

    let (result, requests, events) = run_create(backend_fixture, replies, sink).await?;
    let error = result.expect_err("an interrupted body must fail the create");
    let ScalewayBackendError::UnreadableCreateResponse(details) = &error else {
        panic!("expected an unreadable-response failure, got {error:?}");
    };
    assert_eq!(details.server_id, "srv-truncated");

    assert_eq!(requests.len(), 5);
    let delete = requests.get(4).context("cleanup delete missing")?;
    assert_eq!(
        request_url(delete)?.path(),
        "/instance/v1/zones/fr-par-2/servers/srv-truncated"
    );

    let [LifecycleEvent::AllocationUncertain { resource_id, .. }] = events.as_slice() else {
        panic!("expected one uncertain allocation, got {events:?}");
    };
    assert_eq!(resource_id.as_deref(), Some("srv-truncated"));
    Ok(())
}

/// Scenario: the HTTP body read fails before any identifier arrived.
///
/// Invariant: nothing is named, so no DELETE is aimed at a guessed target and
/// the message says the server was not cleaned up.
#[rstest]
#[tokio::test]
async fn an_interrupted_body_without_an_id_sends_no_delete(
    backend_fixture: ScalewayBackend,
) -> Result<()> {
    let sink = Arc::new(RecordingSink::default());
    let replies = vec![
        catalogue_reply(),
        image_page(),
        empty_image_page(),
        Reply::new(201, r#"{"server":{"id":"srv-"#).interrupted(16),
    ];

    let (result, requests, events) = run_create(backend_fixture, replies, sink).await?;
    let error = result.expect_err("an interrupted body must fail the create");
    assert!(error.to_string().contains("not cleaned up"), "{error}");
    assert_eq!(requests.len(), 4, "no DELETE may follow an unknown id");
    let [LifecycleEvent::AllocationUncertain { resource_id, .. }] = events.as_slice() else {
        panic!("expected one uncertain allocation, got {events:?}");
    };
    assert_eq!(resource_id.as_deref(), None);
    Ok(())
}

/// Scenario: a response names two different servers.
///
/// Invariant: the identity is ambiguous, so no DELETE is aimed at either one.
#[rstest]
#[tokio::test]
async fn a_duplicate_create_id_sends_no_delete(backend_fixture: ScalewayBackend) -> Result<()> {
    let sink = Arc::new(RecordingSink::default());
    let replies = vec![
        catalogue_reply(),
        image_page(),
        empty_image_page(),
        Reply::new(
            201,
            r#"{"server":{"id":"srv-a","id":"srv-b","state":"stopped"}}"#,
        ),
    ];

    let (result, requests, events) = run_create(backend_fixture, replies, sink).await?;
    let error = result.expect_err("a duplicate id must fail the create");
    assert!(error.to_string().contains("not cleaned up"), "{error}");
    assert_eq!(requests.len(), 4, "no DELETE may target an ambiguous id");
    let [LifecycleEvent::AllocationUncertain { resource_id, .. }] = events.as_slice() else {
        panic!("expected one uncertain allocation, got {events:?}");
    };
    assert_eq!(resource_id.as_deref(), None);
    Ok(())
}

/// Scenario: a response repeats `server.id` with a null second value.
///
/// Invariant: the conflicting fields do not establish a trustworthy identity,
/// so no DELETE is aimed at the earlier string.
#[rstest]
#[tokio::test]
async fn a_conflicting_create_id_sends_no_delete(backend_fixture: ScalewayBackend) -> Result<()> {
    let sink = Arc::new(RecordingSink::default());
    let replies = vec![
        catalogue_reply(),
        image_page(),
        empty_image_page(),
        Reply::new(
            201,
            r#"{"server":{"id":"srv-a","id":null,"state":"stopped"}}"#,
        ),
    ];

    let (result, requests, events) = run_create(backend_fixture, replies, sink).await?;
    let error = result.expect_err("a conflicting id must fail the create");
    assert!(error.to_string().contains("not cleaned up"), "{error}");
    assert_eq!(requests.len(), 4, "no DELETE may target an ambiguous id");
    let [LifecycleEvent::AllocationUncertain { resource_id, .. }] = events.as_slice() else {
        panic!("expected one uncertain allocation, got {events:?}");
    };
    assert_eq!(resource_id.as_deref(), None);
    Ok(())
}

/// Scenario: an unreadable response carries a padded identifier.
///
/// Invariant: the value is not trimmed into a DELETE target, because the
/// provider did not name that trimmed server.
#[rstest]
#[tokio::test]
async fn a_padded_create_id_sends_no_delete(backend_fixture: ScalewayBackend) -> Result<()> {
    let sink = Arc::new(RecordingSink::default());
    let replies = vec![
        catalogue_reply(),
        image_page(),
        empty_image_page(),
        Reply::new(201, r#"{"server":{"id":" srv-a ","state":42}}"#),
    ];

    let (result, requests, events) = run_create(backend_fixture, replies, sink).await?;
    let error = result.expect_err("a padded identifier must fail the create");
    assert!(error.to_string().contains("not cleaned up"), "{error}");
    assert_eq!(requests.len(), 4, "no DELETE may target a trimmed id");
    let [LifecycleEvent::AllocationUncertain { resource_id, .. }] = events.as_slice() else {
        panic!("expected one uncertain allocation, got {events:?}");
    };
    assert_eq!(resource_id.as_deref(), None);
    Ok(())
}
