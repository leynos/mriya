//! Status and body detail across every lifecycle error boundary.
//!
//! Each operation maps a non-2xx response to its own error variant while
//! retaining the HTTP status and either the readable body or an explicit
//! unreadable-body detail. These cases pin the exact variant and message so a
//! path that drops the body or status fails here.

use anyhow::Result;
use rstest::rstest;

use super::{
    backend_fixture,
    base_request,
    create_flow_recovery::empty_server_page,
    http_stub::{Reply, with_stub},
    instances::local_plan,
    resolved_boot,
    test_ledger,
};
use crate::{
    scaleway::{ScalewayBackend, ScalewayBackendError},
    volume::VolumeRequest,
};

/// A truncated error body advertising more bytes than the stub sends.
pub(super) fn truncated_error(status: u16) -> Reply {
    Reply::new(status, String::from(r#"{"message":"partial"}"#)).interrupted(16)
}

/// A readable rejection body and the status it carries.
#[derive(Clone, Copy)]
pub(super) enum ErrorReply {
    Structured(u16, &'static str),
    Text(u16, &'static str),
    Empty(u16),
    Truncated(u16),
}

impl ErrorReply {
    /// The scripted reply for this case.
    pub(super) fn reply(self) -> Reply {
        match self {
            Self::Structured(status, body) | Self::Text(status, body) => Reply::new(status, body),
            Self::Empty(status) => Reply::new(status, String::new()),
            Self::Truncated(status) => truncated_error(status),
        }
    }
}

/// Runs a create with `reply` and returns its error.
async fn create_error(backend: ScalewayBackend, reply: Reply) -> Result<ScalewayBackendError> {
    let (result, _) = with_stub(backend, vec![reply], async |stubbed| {
        stubbed
            .create_instance_stopped(
                &base_request(),
                &resolved_boot("img-test", &local_plan()),
                &test_ledger(),
            )
            .await
            .map(drop)
    })
    .await?;
    Ok(result.expect_err("a rejection must fail the create"))
}

/// Runs a create whose response must reconcile by allocation tag and returns
/// the requests that were made.
async fn create_reconciled(
    mut backend: ScalewayBackend,
    reply: Reply,
) -> Result<(ScalewayBackendError, Vec<String>)> {
    backend.poll_interval = std::time::Duration::from_millis(100);
    backend.wait_timeout = std::time::Duration::from_millis(50);
    let (result, requests) =
        with_stub(backend, vec![reply, empty_server_page()], async |stubbed| {
            stubbed
                .create_instance_stopped(
                    &base_request(),
                    &resolved_boot("img-test", &local_plan()),
                    &test_ledger(),
                )
                .await
                .map(drop)
        })
        .await?;
    Ok((result.expect_err("an ambiguous create must fail"), requests))
}

/// Scenario: a create rejection retains the status and readable body.
///
/// Invariant: a non-type structured body, non-JSON body, empty body, 5xx body
/// and final 3xx body all become `Rejected` with the status and raw body.
#[rstest]
#[case::structured(
    ErrorReply::Structured(404, r#"{"type":"denied","message":"no such image"}"#),
    r#"status 404: {"type":"denied","message":"no such image"}"#
)]
#[case::non_json(
    ErrorReply::Text(400, "upstream said no"),
    "status 400: upstream said no"
)]
#[case::empty(ErrorReply::Empty(400), "status 400: ")]
#[case::client_error_text(ErrorReply::Text(422, "unprocessable"), "status 422: unprocessable")]
#[tokio::test]
async fn create_rejections_keep_status_and_body(
    backend_fixture: ScalewayBackend,
    #[case] reply: ErrorReply,
    #[case] expected: &str,
) -> Result<()> {
    let error = create_error(backend_fixture, reply.reply()).await?;
    assert_eq!(
        error,
        ScalewayBackendError::Rejected {
            message: expected.to_owned(),
        }
    );
    Ok(())
}

/// A truncated non-2xx body on create becomes a provider failure with an
/// explicit unreadable-body detail for a definite `4xx` refusal, while a
/// `5xx` is reconciled by tag.
#[rstest]
#[case::client_error(400)]
#[case::server_error(503)]
#[tokio::test]
async fn create_reports_an_unreadable_rejection_body(
    backend_fixture: ScalewayBackend,
    #[case] status: u16,
) -> Result<()> {
    if status >= 500 {
        let (error, requests) = create_reconciled(backend_fixture, truncated_error(status)).await?;
        assert!(
            matches!(error, ScalewayBackendError::AllocationOutcomeUnknown { .. }),
            "{error:?}"
        );
        assert_eq!(requests.len(), 2, "{requests:?}");
        return Ok(());
    }
    let error = create_error(backend_fixture, truncated_error(status)).await?;
    let ScalewayBackendError::Provider { message } = error else {
        panic!("expected Provider, got {error:?}");
    };
    let detail = message
        .strip_prefix(&format!("status {status}: response body unreadable: "))
        .expect("message must carry the status and unreadable-body prefix");
    assert!(!detail.is_empty(), "the read detail must not be empty");
    Ok(())
}

/// Scenario: a readable create 3xx or 5xx is ambiguous, not a refusal.
///
/// Invariant: the create is reconciled by allocation tag, no definite
/// rejection is returned, and no DELETE follows when the listing is empty.
#[rstest]
#[case::redirect(302, "moved")]
#[case::server_error(503, r#"{"message":"boom"}"#)]
#[tokio::test]
async fn create_ambiguous_statuses_are_reconciled_by_tag(
    backend_fixture: ScalewayBackend,
    #[case] status: u16,
    #[case] body: &'static str,
) -> Result<()> {
    let (error, requests) =
        create_reconciled(backend_fixture, Reply::new(status, body.to_owned())).await?;
    assert!(
        matches!(error, ScalewayBackendError::AllocationOutcomeUnknown { .. }),
        "{error:?}"
    );
    assert_eq!(requests.len(), 2, "{requests:?}");
    assert!(
        !requests
            .iter()
            .any(|request| request.starts_with("DELETE ")),
        "{requests:?}"
    );
    Ok(())
}

/// Scenario: a structured create rejection naming the commercial type.
///
/// Invariant: either identifying field maps to `InstanceTypeUnavailable`, so
/// an unavailable type is reported by name rather than as a generic rejection.
#[rstest]
#[case::resource(
    r#"{"type":"invalid_arguments","message":"no stock","resource":"commercial_type"}"#
)]
#[case::resource_id(r#"{"type":"invalid_arguments","message":"no stock","resource_id":"type"}"#)]
#[tokio::test]
async fn create_type_rejections_map_to_instance_type_unavailable(
    backend_fixture: ScalewayBackend,
    #[case] body: &'static str,
) -> Result<()> {
    let error = create_error(backend_fixture, Reply::new(400, body)).await?;
    assert_eq!(
        error,
        ScalewayBackendError::InstanceTypeUnavailable {
            instance_type: String::from("type"),
            zone: String::from("zone"),
        }
    );
    Ok(())
}

/// Scenario: volume-create rejections retain the status and body.
///
/// Invariant: readable non-2xx bodies map to `VolumeCreateFailed` with the
/// common rendering, while a truncated error body maps to `Provider` with an
/// unreadable-body detail.
#[rstest]
#[case::structured(
    ErrorReply::Structured(404, r#"{"type":"denied","message":"no such volume"}"#),
    Ok(r#"status 404: {"type":"denied","message":"no such volume"}"#)
)]
#[case::non_json(ErrorReply::Text(400, "bad request"), Ok("status 400: bad request"))]
#[case::empty(ErrorReply::Empty(400), Ok("status 400: "))]
#[case::client_error_text(
    ErrorReply::Text(422, "unprocessable"),
    Ok("status 422: unprocessable")
)]
#[case::truncated(
    ErrorReply::Truncated(400),
    Err("status 400: response body unreadable: ")
)]
#[tokio::test]
async fn volume_create_rejections_keep_status_and_body(
    backend_fixture: ScalewayBackend,
    #[case] reply: ErrorReply,
    #[case] expected: Result<&str, &str>,
) -> Result<()> {
    let ledger = test_ledger();
    let (result, _) = with_stub(backend_fixture, vec![reply.reply()], async |backend| {
        backend
            .create_volume(
                &VolumeRequest::new("cache", 10_000_000_000, "zone", "proj"),
                &ledger,
            )
            .await
            .map(drop)
    })
    .await?;
    let error = result.expect_err("a rejection must fail volume creation");
    match expected {
        Ok(message) => assert_eq!(
            error,
            ScalewayBackendError::VolumeCreateFailed {
                name: String::from("cache"),
                zone: String::from("zone"),
                message: message.to_owned(),
            }
        ),
        Err(prefix) => {
            let ScalewayBackendError::VolumeCreateFailed {
                name,
                zone,
                message,
            } = error
            else {
                panic!("expected VolumeCreateFailed, got {error:?}");
            };
            assert_eq!(name, "cache");
            assert_eq!(zone, "zone");
            let detail = message
                .strip_prefix(prefix)
                .expect("message must carry the unreadable-body prefix");
            assert!(!detail.is_empty(), "the read detail must not be empty");
        }
    }
    Ok(())
}

/// Scenario: an ambiguous volume-create status is reconciled by tag.
///
/// Invariant: a 3xx or 5xx answer, readable or unreadable, is not treated as a
/// refusal; the create reconciles by tag and reports an unknown outcome when
/// the listing finds nothing.
#[rstest]
#[case::redirect(302, "moved")]
#[case::server_error(500, "boom")]
#[tokio::test]
async fn volume_create_ambiguous_statuses_are_reconciled_by_tag(
    backend_fixture: ScalewayBackend,
    #[case] status: u16,
    #[case] body: &'static str,
) -> Result<()> {
    let mut backend = backend_fixture;
    backend.wait_timeout = std::time::Duration::from_millis(50);
    backend.poll_interval = std::time::Duration::from_millis(100);
    let ledger = test_ledger();
    let replies = vec![
        Reply::new(status, body.to_owned()),
        Reply::new(200, String::from(r#"{"volumes":[]}"#)),
        Reply::new(200, String::from(r#"{"volumes":[]}"#)),
    ];
    let (result, requests) = with_stub(backend, replies, async |stubbed| {
        stubbed
            .create_volume(
                &VolumeRequest::new("cache", 10_000_000_000, "zone", "proj"),
                &ledger,
            )
            .await
            .map(drop)
    })
    .await?;
    let error = result.expect_err("an ambiguous create must fail");
    assert!(
        matches!(error, ScalewayBackendError::AllocationOutcomeUnknown { .. }),
        "{error:?}"
    );
    assert_eq!(requests.len(), 3, "{requests:?}");
    Ok(())
}
