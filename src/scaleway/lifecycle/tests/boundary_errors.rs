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
    handle,
    http_stub::{Reply, with_stub},
    instances::local_plan,
    volumes::local_root,
};
use crate::{
    backend::InstanceHandle,
    scaleway::{ScalewayBackend, ScalewayBackendError},
    volume::VolumeRequest,
};

/// A truncated error body advertising more bytes than the stub sends.
fn truncated_error(status: u16) -> Reply {
    Reply::new(status, String::from(r#"{"message":"partial"}"#)).interrupted(16)
}

/// A readable rejection body and the status it carries.
#[derive(Clone, Copy)]
enum ErrorReply {
    Structured(u16, &'static str),
    Text(u16, &'static str),
    Empty(u16),
    Truncated(u16),
}

impl ErrorReply {
    /// The scripted reply for this case.
    fn reply(self) -> Reply {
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
            .create_instance_stopped(&base_request(), "img-test", &local_plan())
            .await
            .map(drop)
    })
    .await?;
    Ok(result.expect_err("a rejection must fail the create"))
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
#[case::server_error(
    ErrorReply::Text(503, r#"{"message":"boom"}"#),
    r#"status 503: {"message":"boom"}"#
)]
#[case::redirect(ErrorReply::Text(302, "moved"), "status 302: moved")]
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
/// explicit unreadable-body detail rather than an empty message.
#[rstest]
#[tokio::test]
async fn create_reports_an_unreadable_rejection_body(
    backend_fixture: ScalewayBackend,
) -> Result<()> {
    let error = create_error(backend_fixture, truncated_error(500)).await?;
    let ScalewayBackendError::Provider { message } = error else {
        panic!("expected Provider, got {error:?}");
    };
    let detail = message
        .strip_prefix("status 500: response body unreadable: ")
        .expect("message must carry the status and unreadable-body prefix");
    assert!(!detail.is_empty(), "the read detail must not be empty");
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
#[case::server_error(ErrorReply::Text(500, "boom"), Ok("status 500: boom"))]
#[case::redirect(ErrorReply::Text(302, "moved"), Ok("status 302: moved"))]
#[case::truncated(
    ErrorReply::Truncated(500),
    Err("status 500: response body unreadable: ")
)]
#[tokio::test]
async fn volume_create_rejections_keep_status_and_body(
    backend_fixture: ScalewayBackend,
    #[case] reply: ErrorReply,
    #[case] expected: Result<&str, &str>,
) -> Result<()> {
    let (result, _) = with_stub(backend_fixture, vec![reply.reply()], async |backend| {
        backend
            .create_volume(&VolumeRequest::new("cache", 10_000_000_000, "zone", "proj"))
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
            let ScalewayBackendError::Provider { message } = error else {
                panic!("expected Provider, got {error:?}");
            };
            let detail = message
                .strip_prefix(prefix)
                .expect("message must carry the unreadable-body prefix");
            assert!(!detail.is_empty(), "the read detail must not be empty");
        }
    }
    Ok(())
}

/// Direction of a PATCH rejection case.
#[derive(Clone, Copy, Debug)]
enum PatchDirection {
    Attach,
    Detach,
}

/// One PATCH rejection case: direction, scripted reply and expected message.
#[derive(Clone, Copy)]
struct PatchCase {
    direction: PatchDirection,
    reply: ErrorReply,
    body: &'static str,
}

impl PatchCase {
    /// The numeric status carried by the scripted reply.
    fn status(self) -> u16 {
        match self.reply {
            ErrorReply::Structured(status, _)
            | ErrorReply::Text(status, _)
            | ErrorReply::Empty(status)
            | ErrorReply::Truncated(status) => status,
        }
    }
}

/// Scenario: attach and detach preserve the numeric status and body detail.
///
/// Invariant: readable bodies stay verbatim in the message, while an
/// unreadable body reports `response body unreadable: ...` and still keeps the
/// numeric status field.
#[rstest]
#[case::attach_structured(PatchCase {
    direction: PatchDirection::Attach,
    reply: ErrorReply::Structured(404, r#"{"type":"denied","message":"no such volume"}"#),
    body: r#"{"type":"denied","message":"no such volume"}"#,
})]
#[case::attach_non_json(PatchCase {
    direction: PatchDirection::Attach,
    reply: ErrorReply::Text(400, "bad patch"),
    body: "bad patch",
})]
#[case::attach_empty(PatchCase {
    direction: PatchDirection::Attach,
    reply: ErrorReply::Empty(400),
    body: "",
})]
#[case::attach_server_error(PatchCase {
    direction: PatchDirection::Attach,
    reply: ErrorReply::Text(500, "boom"),
    body: "boom",
})]
#[case::attach_redirect(PatchCase {
    direction: PatchDirection::Attach,
    reply: ErrorReply::Text(302, "moved"),
    body: "moved",
})]
#[case::detach_structured(PatchCase {
    direction: PatchDirection::Detach,
    reply: ErrorReply::Structured(404, r#"{"type":"denied","message":"no such volume"}"#),
    body: r#"{"type":"denied","message":"no such volume"}"#,
})]
#[case::detach_non_json(PatchCase {
    direction: PatchDirection::Detach,
    reply: ErrorReply::Text(400, "bad patch"),
    body: "bad patch",
})]
#[case::detach_empty(PatchCase {
    direction: PatchDirection::Detach,
    reply: ErrorReply::Empty(400),
    body: "",
})]
#[case::detach_server_error(PatchCase {
    direction: PatchDirection::Detach,
    reply: ErrorReply::Text(500, "boom"),
    body: "boom",
})]
#[case::detach_redirect(PatchCase {
    direction: PatchDirection::Detach,
    reply: ErrorReply::Text(302, "moved"),
    body: "moved",
})]
#[tokio::test]
async fn attach_and_detach_keep_status_and_body(
    backend_fixture: ScalewayBackend,
    handle: InstanceHandle,
    #[case] case: PatchCase,
) -> Result<()> {
    let direction = case.direction;
    let mut replies = vec![case.reply.reply()];
    if matches!(direction, PatchDirection::Detach) {
        replies.insert(0, super::volumes_detach::attached_instance());
    }
    let (result, _) = with_stub(backend_fixture, replies, async |stubbed| match direction {
        PatchDirection::Attach => {
            stubbed
                .attach_volume(&handle, "vol-cache", &local_root())
                .await
        }
        PatchDirection::Detach => stubbed.detach_volume(&handle, "vol-cache").await,
    })
    .await?;
    let error = result.expect_err("a rejected PATCH must fail");
    let status = case.status();
    match direction {
        PatchDirection::Attach => assert_eq!(
            error,
            ScalewayBackendError::VolumeAttachmentFailed {
                volume_id: String::from("vol-cache"),
                instance_id: String::from("id"),
                status,
                message: case.body.to_owned(),
            }
        ),
        PatchDirection::Detach => assert_eq!(
            error,
            ScalewayBackendError::VolumeDetachFailed {
                volume_id: String::from("vol-cache"),
                instance_id: String::from("id"),
                status,
                message: case.body.to_owned(),
            }
        ),
    }
    Ok(())
}

/// Scenario: a truncated error body on an attachment PATCH.
///
/// Invariant: the numeric status is preserved and the message names the
/// unreadable body with a non-empty detail instead of becoming empty.
#[rstest]
#[case::attach(PatchDirection::Attach)]
#[case::detach(PatchDirection::Detach)]
#[tokio::test]
async fn attach_and_detach_report_an_unreadable_rejection_body(
    backend_fixture: ScalewayBackend,
    handle: InstanceHandle,
    #[case] direction: PatchDirection,
) -> Result<()> {
    let mut replies = vec![truncated_error(503)];
    if matches!(direction, PatchDirection::Detach) {
        replies.insert(0, super::volumes_detach::attached_instance());
    }
    let (result, _) = with_stub(backend_fixture, replies, async |backend| match direction {
        PatchDirection::Attach => {
            backend
                .attach_volume(&handle, "vol-cache", &local_root())
                .await
        }
        PatchDirection::Detach => backend.detach_volume(&handle, "vol-cache").await,
    })
    .await?;
    let error = result.expect_err("a truncated rejection must fail");
    let expected_variant = match direction {
        PatchDirection::Attach => {
            matches!(&error, ScalewayBackendError::VolumeAttachmentFailed { .. })
        }
        PatchDirection::Detach => matches!(&error, ScalewayBackendError::VolumeDetachFailed { .. }),
    };
    assert!(
        expected_variant,
        "expected the {direction:?} variant, got {error:?}"
    );
    let (volume_id, instance_id, status, message) = match error {
        ScalewayBackendError::VolumeAttachmentFailed {
            volume_id,
            instance_id,
            status,
            message,
        }
        | ScalewayBackendError::VolumeDetachFailed {
            volume_id,
            instance_id,
            status,
            message,
        } => (volume_id, instance_id, status, message),
        other => panic!("unexpected PATCH error variant {other:?}"),
    };
    assert_eq!(volume_id, "vol-cache");
    assert_eq!(instance_id, "id");
    assert_eq!(status, 503);
    let detail = message
        .strip_prefix("response body unreadable: ")
        .expect("message must carry the unreadable-body prefix");
    assert!(!detail.is_empty(), "the read detail must not be empty");
    Ok(())
}
