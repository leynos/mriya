//! Edge paths of the identity-checked reads and the power-off wait.
//!
//! Every provider read is checked against the record that asked for it, and a
//! 404 is confirmed by a listing before it counts as absence. These cases pin
//! the contradictory and missing results the happy-path suites never send.

use std::time::Duration;

use anyhow::Result;
use rstest::rstest;

use super::{
    backend_fixture,
    http_stub::{Reply, StubApi},
};
use crate::{
    ownership::ResourceRef,
    scaleway::{
        ScalewayBackend,
        ScalewayBackendError,
        lifecycle::{
            api::{Operation, collect_pages},
            instances::{
                ExpectedScope,
                ExpectedServer,
                FetchedIdentity,
                ensure_identity,
                verify_server_identity,
            },
            models::{Presence, ServerModel},
        },
    },
};

/// Points `backend` at a stub scripting `replies` in order.
async fn backend_at(
    mut backend: ScalewayBackend,
    replies: Vec<Reply>,
) -> Result<(ScalewayBackend, StubApi)> {
    let stub = StubApi::start(replies).await?;
    backend.instance_api_base.clone_from(&stub.base_url);
    backend.block_api_base.clone_from(&stub.block_base_url);
    Ok((backend, stub))
}

/// Decodes a server model from `json`.
fn server(json: &str) -> ServerModel {
    serde_json::from_str(json).expect("the server fixture should decode")
}

/// A server response naming `id` in `zone`/`project`.
fn server_response(id: &str, zone: &str, project: &str) -> String {
    format!(r#"{{"server":{{"id":"{id}","zone":"{zone}","project":"{project}"}}}}"#)
}

/// A running server response naming `id` in `zone`/`project`.
fn running_server(id: &str, zone: &str, project: &str) -> String {
    format!(
        r#"{{"server":{{"id":"{id}","zone":"{zone}","project":"{project}","state":"running"}}}}"#
    )
}

#[rstest]
#[tokio::test]
async fn identity_checks_reject_a_contradicting_identifier_or_scope() {
    let model = server(r#"{"id":"srv-1","zone":"zone","project":"proj"}"#);
    let expected = ExpectedServer {
        operation: Operation("get server"),
        id: "srv-1",
        zone: "zone",
        project: "proj",
    };
    assert!(verify_server_identity(&model, expected).is_ok());

    let wrong_id = ExpectedServer {
        id: "srv-2",
        ..expected
    };
    let error = verify_server_identity(&model, wrong_id)
        .expect_err("a different identifier must be rejected");
    assert!(error.to_string().contains("returned srv-1"), "{error}");

    let fetched = |zone: &'static str, project: &'static str| FetchedIdentity {
        operation: Operation("list servers"),
        id: "srv-1",
        zone,
        project,
    };
    let scope = ExpectedScope {
        zone: "zone",
        project: "proj",
    };
    let zone_error = ensure_identity(fetched("other", "proj"), scope)
        .expect_err("a contradicting zone must be rejected");
    assert!(
        zone_error.to_string().contains("in zone other"),
        "{zone_error}"
    );
    let project_error = ensure_identity(fetched("zone", "other"), scope)
        .expect_err("a contradicting project must be rejected");
    assert!(
        project_error.to_string().contains("in project other"),
        "{project_error}"
    );
    assert!(ensure_identity(fetched("", ""), scope).is_ok());
}

#[rstest]
#[tokio::test]
async fn a_server_read_with_an_undecodable_body_is_a_provider_error(
    backend_fixture: ScalewayBackend,
) -> Result<()> {
    let (backend, stub) = backend_at(backend_fixture, vec![Reply::new(200, "not json")]).await?;

    let result = backend
        .get_server(&ResourceRef::server("srv-1", "zone"))
        .await;

    assert!(
        matches!(
            result,
            Err(ScalewayBackendError::Provider { ref message })
                if message.contains("error decoding response body")
        ),
        "{result:?}"
    );
    drop(stub);
    Ok(())
}

#[rstest]
#[tokio::test]
async fn a_confirmed_absence_requires_the_listing_to_lack_the_identifier(
    backend_fixture: ScalewayBackend,
) -> Result<()> {
    let replies = vec![
        Reply::new(404, "gone"),
        Reply::new(
            200,
            r#"{"servers":[{"id":"someone-else","zone":"zone","project":"proj"}]}"#,
        ),
        Reply::new(200, r#"{"servers":[]}"#),
    ];
    let (backend, stub) = backend_at(backend_fixture, replies).await?;

    let result = backend
        .server_presence(&ResourceRef::server("srv-1", "zone"), "proj")
        .await;

    assert!(
        matches!(result, Ok(Presence::ConfirmedAbsent)),
        "{result:?}"
    );
    let requests = stub.finish().await?;
    assert_eq!(requests.len(), 3);
    Ok(())
}

#[rstest]
#[tokio::test]
async fn a_listing_row_with_a_contradicting_zone_is_an_error(
    backend_fixture: ScalewayBackend,
) -> Result<()> {
    let replies = vec![
        Reply::new(404, "gone"),
        Reply::new(
            200,
            r#"{"servers":[{"id":"srv-1","zone":"other","project":"proj"}]}"#,
        ),
        Reply::new(200, r#"{"servers":[]}"#),
    ];
    let (backend, stub) = backend_at(backend_fixture, replies).await?;

    let result = backend
        .server_presence(&ResourceRef::server("srv-1", "zone"), "proj")
        .await;

    assert!(
        matches!(
            result,
            Err(ScalewayBackendError::Provider { ref message }) if message.contains("in zone other")
        ),
        "{result:?}"
    );
    drop(stub);
    Ok(())
}

#[rstest]
#[tokio::test]
async fn a_shutdown_wait_confirms_absence_through_the_listing(
    backend_fixture: ScalewayBackend,
) -> Result<()> {
    let replies = vec![
        Reply::new(404, "gone"),
        Reply::new(404, "gone"),
        Reply::new(200, r#"{"servers":[]}"#),
    ];
    let (backend, stub) = backend_at(backend_fixture, replies).await?;

    backend
        .wait_for_stopped_state("zone", "srv-1", "proj")
        .await
        .expect("a server confirmed absent is settled");

    assert_eq!(stub.finish().await?.len(), 3);
    Ok(())
}

#[rstest]
#[tokio::test]
async fn a_shutdown_wait_times_out_on_a_server_that_never_stops(
    mut backend_fixture: ScalewayBackend,
) -> Result<()> {
    backend_fixture.wait_timeout = Duration::ZERO;
    let (backend, stub) = backend_at(
        backend_fixture,
        vec![Reply::new(200, running_server("srv-1", "zone", "proj"))],
    )
    .await?;

    let result = backend
        .wait_for_stopped_state("zone", "srv-1", "proj")
        .await;

    assert!(
        matches!(result, Err(ScalewayBackendError::Timeout { .. })),
        "{result:?}"
    );
    drop(stub);
    Ok(())
}

#[rstest]
#[tokio::test]
async fn a_shutdown_wait_rejects_a_different_server(
    backend_fixture: ScalewayBackend,
) -> Result<()> {
    let (backend, stub) = backend_at(
        backend_fixture,
        vec![Reply::new(200, server_response("other", "zone", "proj"))],
    )
    .await?;

    let result = backend
        .wait_for_stopped_state("zone", "srv-1", "proj")
        .await;

    assert!(
        matches!(
            result,
            Err(ScalewayBackendError::Provider { ref message }) if message.contains("returned other")
        ),
        "{result:?}"
    );
    drop(stub);
    Ok(())
}

#[rstest]
#[tokio::test]
async fn collect_pages_stops_at_the_safety_bound() {
    let result = collect_pages(Operation("list things"), |_page| async {
        Ok::<_, ScalewayBackendError>(vec![1_u8])
    })
    .await;

    assert!(
        matches!(
            result,
            Err(ScalewayBackendError::Provider { ref message })
                if message.contains("did not terminate")
        ),
        "{result:?}"
    );
}
