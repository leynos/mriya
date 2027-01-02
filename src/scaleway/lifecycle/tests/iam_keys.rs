//! Loopback tests for the IAM project SSH-key listing.
//!
//! Every case scripts one or more replies, asserts the exact request the
//! provider would have received (method, path, query and token), and
//! classifies the result. Failures must never produce `Empty`.

use anyhow::{Context, Result, bail, ensure};
use rstest::rstest;

use super::{
    backend_fixture,
    http_stub::{CapturedRequest, Reply, RequestHeader, request_url, with_stub},
};
use crate::{
    backend::{ProjectKeyStatus, ProjectKeyUnknownCause},
    scaleway::ScalewayBackend,
};

/// Whether the scripted page's entries are enabled or disabled.
#[derive(Clone, Copy)]
pub(super) enum KeyState {
    Enabled,
    Disabled,
}

/// One page of keys in `state` with the given total count.
pub(super) fn key_page(state: KeyState, count: usize, total: u64) -> Reply {
    let (prefix, disabled, material) = match state {
        KeyState::Enabled => ("key", "false", "ssh-ed25519 AAAA secret-material"),
        KeyState::Disabled => ("off", "true", "ssh-ed25519 BBBB secret-material"),
    };
    let keys = (0..count)
        .map(|index| {
            format!(
                r#"{{"id":"{prefix}-{index}","name":"{prefix}{index}","disabled":{disabled},"public_key":"{material}"}}"#
            )
        })
        .collect::<Vec<_>>()
        .join(",");
    Reply::new(
        200,
        format!(r#"{{"ssh_keys":[{keys}],"total_count":{total}}}"#),
    )
}

/// Calls `project_key_status` for `project_id` against a scripted backend.
pub(super) async fn status_for(
    backend: ScalewayBackend,
    project_id: &str,
    replies: Vec<Reply>,
) -> Result<(ProjectKeyStatus, Vec<String>)> {
    let (result, requests) = with_stub(backend, replies, async |stub_backend| {
        Ok(stub_backend.project_key_status(project_id).await)
    })
    .await?;
    let status = result?;
    Ok((status, requests))
}

/// Extracts the cause and detail from an `Unknown` status, failing on any
/// other state.
pub(super) fn unknown_parts(
    status: ProjectKeyStatus,
    context: &str,
) -> Result<(ProjectKeyUnknownCause, String)> {
    match status {
        ProjectKeyStatus::Unknown { cause, detail } => Ok((cause, detail)),
        other => bail!("{context}, got {other:?}"),
    }
}

/// Calls `project_key_status` for the backend fixture's configured project.
pub(super) async fn status(
    backend: ScalewayBackend,
    replies: Vec<Reply>,
) -> Result<(ProjectKeyStatus, Vec<String>)> {
    status_for(backend, "proj", replies).await
}

/// Returns the captured request at `index`, or an error when it was not made.
pub(super) fn request_at(requests: &[String], index: usize) -> Result<&str> {
    requests
        .get(index)
        .map(String::as_str)
        .with_context(|| format!("request {index} should be captured"))
}

/// Asserts a captured request targets the IAM SSH-key listing with the
/// documented query and token.
pub(super) fn assert_iam_listing_request(request: &str, page: u32) -> Result<()> {
    ensure!(
        request.starts_with("GET /iam/v1alpha1/ssh-keys?"),
        "unexpected request line: {request}"
    );
    let url = request_url(request)?;
    ensure!(
        url.path() == "/iam/v1alpha1/ssh-keys",
        "unexpected path: {}",
        url.path()
    );
    let query: std::collections::HashMap<String, String> = url
        .query_pairs()
        .map(|(key, value)| (key.into_owned(), value.into_owned()))
        .collect();
    ensure!(
        query.get("project_id").map(String::as_str) == Some("proj"),
        "project_id query: {:?}",
        query.get("project_id")
    );
    ensure!(
        query.get("disabled").map(String::as_str) == Some("false"),
        "disabled query: {:?}",
        query.get("disabled")
    );
    ensure!(
        query.get("page_size").map(String::as_str) == Some("100"),
        "page_size query: {:?}",
        query.get("page_size")
    );
    let expected_page = page.to_string();
    ensure!(
        query.get("page").map(String::as_str) == Some(expected_page.as_str()),
        "page query: {:?}",
        query.get("page")
    );
    ensure!(
        CapturedRequest(request).header(RequestHeader::AuthToken) == Some("dummy"),
        "auth token header missing"
    );
    Ok(())
}

/// One enabled key yields `Present { count: 1 }`.
#[rstest]
#[tokio::test]
async fn one_enabled_key_is_present(backend_fixture: ScalewayBackend) -> Result<()> {
    let (status, requests) =
        status(backend_fixture, vec![key_page(KeyState::Enabled, 1, 1)]).await?;

    assert_eq!(status, ProjectKeyStatus::Present { count: 1 });
    assert_iam_listing_request(request_at(&requests, 0)?, 1)?;
    Ok(())
}

/// Only disabled keys yield `Empty` once the listing is complete.
#[rstest]
#[tokio::test]
async fn disabled_only_keys_are_empty(backend_fixture: ScalewayBackend) -> Result<()> {
    let (status, requests) =
        status(backend_fixture, vec![key_page(KeyState::Disabled, 2, 2)]).await?;

    assert_eq!(status, ProjectKeyStatus::Empty);
    assert_iam_listing_request(request_at(&requests, 0)?, 1)?;
    Ok(())
}

/// An empty listing yields `Empty`.
#[rstest]
#[tokio::test]
async fn an_empty_listing_is_empty(backend_fixture: ScalewayBackend) -> Result<()> {
    let (status, _) = status(
        backend_fixture,
        vec![Reply::new(200, r#"{"ssh_keys":[],"total_count":0}"#)],
    )
    .await?;

    assert_eq!(status, ProjectKeyStatus::Empty);
    Ok(())
}

/// Two pages are followed until the collected count reaches `total_count`.
#[rstest]
#[tokio::test]
async fn two_pages_are_followed_to_the_total(backend_fixture: ScalewayBackend) -> Result<()> {
    // The first page is full with disabled keys; the second carries one
    // disabled key and one enabled key, proving pagination continues past a
    // full page of disabled entries.
    let first = key_page(KeyState::Disabled, 100, 102);
    let second = Reply::new(
        200,
        format!(
            r#"{{"ssh_keys":[{},{{"id":"on","disabled":false}}],"total_count":102}}"#,
            (0..1)
                .map(|_| r#"{"id":"off-100","disabled":true}"#.to_owned())
                .collect::<Vec<_>>()
                .join(",")
        ),
    );
    let (status, requests) = status(backend_fixture, vec![first, second]).await?;

    assert_eq!(
        status,
        ProjectKeyStatus::Present { count: 1 },
        "the enabled key on page 2 must be found"
    );
    assert_eq!(requests.len(), 2, "two pages must be requested");
    assert_iam_listing_request(request_at(&requests, 0)?, 1)?;
    assert_iam_listing_request(request_at(&requests, 1)?, 2)?;
    Ok(())
}

/// A 403 `permissions_denied` listing is `Unknown` with the `Forbidden`
/// cause and the provider detail, never `Empty`.
#[rstest]
#[tokio::test]
async fn a_forbidden_listing_is_unknown_with_forbidden_cause(
    backend_fixture: ScalewayBackend,
) -> Result<()> {
    let forbidden = Reply::new(
        403,
        r#"{"type":"permissions_denied","message":"insufficient permissions"}"#,
    );
    let (status, requests) = status(backend_fixture, vec![forbidden]).await?;

    let ProjectKeyStatus::Unknown { cause, detail } = status else {
        bail!("a forbidden listing must be Unknown, got {status:?}");
    };
    assert_eq!(cause, ProjectKeyUnknownCause::Forbidden);
    assert!(detail.contains("permissions_denied"), "{detail}");
    assert!(detail.contains("insufficient permissions"), "{detail}");
    assert!(!detail.contains("SSHKeysReadOnly"), "{detail}");
    assert!(!detail.contains("no project keys"), "{detail}");
    assert_iam_listing_request(request_at(&requests, 0)?, 1)?;
    Ok(())
}

/// A 500 response is `Unknown`, never `Empty`.
#[rstest]
#[tokio::test]
async fn a_server_error_is_unknown(backend_fixture: ScalewayBackend) -> Result<()> {
    let (status, _) = status(
        backend_fixture,
        vec![Reply::new(
            500,
            r#"{"type":"internal_error","message":"boom"}"#,
        )],
    )
    .await?;

    let (cause, detail) = unknown_parts(status, "a 500 must be Unknown")?;
    assert_eq!(cause, ProjectKeyUnknownCause::Unavailable);
    assert!(detail.contains("HTTP 500"), "{detail}");
    Ok(())
}

/// An undecodable body is `Unknown`, never `Empty`.
#[rstest]
#[tokio::test]
async fn an_undecodable_body_is_unknown(backend_fixture: ScalewayBackend) -> Result<()> {
    let (status, _) = status(backend_fixture, vec![Reply::new(200, "this is not JSON")]).await?;

    let (cause, detail) = unknown_parts(status, "an undecodable body must be Unknown")?;
    assert_eq!(cause, ProjectKeyUnknownCause::Undecodable);
    assert!(detail.contains("decoded"), "{detail}");
    Ok(())
}

/// A short page that claims a larger `total_count` is inconsistent and must be
/// `Unknown`, never `Empty`.
#[rstest]
#[tokio::test]
async fn a_short_page_before_the_total_is_unknown(backend_fixture: ScalewayBackend) -> Result<()> {
    let (status, _) = status(backend_fixture, vec![key_page(KeyState::Disabled, 1, 5)]).await?;

    let (cause, detail) = unknown_parts(status, "an inconsistent page count must be Unknown")?;
    assert_eq!(cause, ProjectKeyUnknownCause::Inconsistent);
    assert!(detail.contains("short page"), "{detail}");
    Ok(())
}

/// A page whose total differs from the first page is inconsistent and must be
/// `Unknown`, never `Empty`.
#[rstest]
#[tokio::test]
async fn a_changed_total_across_pages_is_unknown(backend_fixture: ScalewayBackend) -> Result<()> {
    let first = key_page(KeyState::Disabled, 100, 101);
    let second = key_page(KeyState::Disabled, 1, 100);
    let (status, requests) = status(backend_fixture, vec![first, second]).await?;

    let (cause, detail) = unknown_parts(status, "a changed total must be Unknown")?;
    assert_eq!(cause, ProjectKeyUnknownCause::Inconsistent);
    assert!(detail.contains("changed total_count"), "{detail}");
    assert_eq!(requests.len(), 2, "both pages must be requested");
    Ok(())
}

/// A listing that returns more keys than its `total_count` is inconsistent and
/// must be `Unknown`, never `Empty`.
#[rstest]
#[tokio::test]
async fn more_keys_than_total_count_is_unknown(backend_fixture: ScalewayBackend) -> Result<()> {
    // `key_page(KeyState::Disabled, 2, 1)` has two entries and claims one total.
    let (status, _) = status(backend_fixture, vec![key_page(KeyState::Disabled, 2, 1)]).await?;

    let (cause, detail) = unknown_parts(
        status,
        "a collected count above total_count must be Unknown",
    )?;
    assert_eq!(cause, ProjectKeyUnknownCause::Inconsistent);
    assert!(detail.contains("across pages"), "{detail}");
    Ok(())
}

/// The listing uses the requested project identifier, not the configured
/// default, so the gate checks the project the request would bill.
#[rstest]
#[tokio::test]
async fn the_listing_uses_the_requested_project(backend_fixture: ScalewayBackend) -> Result<()> {
    let (status, requests) = status_for(
        backend_fixture,
        "other-project",
        vec![key_page(KeyState::Enabled, 1, 1)],
    )
    .await?;

    assert_eq!(status, ProjectKeyStatus::Present { count: 1 });
    let request = request_at(&requests, 0)?;
    let url = request_url(request)?;
    let query: std::collections::HashMap<String, String> = url
        .query_pairs()
        .map(|(key, value)| (key.into_owned(), value.into_owned()))
        .collect();
    assert_eq!(
        query.get("project_id").map(String::as_str),
        Some("other-project"),
        "the requested project must be sent: {query:?}"
    );
    Ok(())
}

/// A transport failure is `Unknown`, never `Empty`.
#[rstest]
#[tokio::test]
async fn a_transport_failure_is_unknown(mut backend_fixture: ScalewayBackend) -> Result<()> {
    use tokio::net::TcpListener;

    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let address = listener.local_addr()?;
    let closer = tokio::spawn(async move {
        let _connection = listener.accept().await;
    });
    backend_fixture.iam_api_base = format!("http://{address}");

    let status = backend_fixture.project_key_status("proj").await;
    closer.await.context("closer task")?;

    let (cause, detail) = unknown_parts(status, "a transport failure must be Unknown")?;
    assert_eq!(cause, ProjectKeyUnknownCause::Unavailable);
    assert!(detail.contains("could not be read"), "{detail}");
    Ok(())
}
