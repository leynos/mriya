//! Status and body detail for Block Storage and read-style requests.
//!
//! Non-2xx responses retain the provider status and either the readable body
//! or an explicit unreadable-body detail. Structured error bodies use the
//! `Api: ...` rendering on read-style calls, while Block Storage failures map
//! to `BlockVolumeReadFailed`.

use anyhow::Result;
use rstest::rstest;

use super::{
    backend_fixture,
    handle,
    http_stub::{Reply, with_stub},
    root_volume::{sbs_plan, sbs_server},
};
use crate::{
    backend::InstanceHandle,
    scaleway::{ScalewayBackend, ScalewayBackendError},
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

/// Scenario: Block Storage read rejections retain the status and body.
///
/// Invariant: non-2xx responses and malformed 2xx bodies map to
/// `BlockVolumeReadFailed`, with the common rendering for status failures.
#[rstest]
#[case::structured(
    ErrorReply::Structured(404, r#"{"type":"denied","message":"no such volume"}"#),
    Ok(r#"status 404: {"type":"denied","message":"no such volume"}"#)
)]
#[case::non_json_client(ErrorReply::Text(400, "bad request"), Ok("status 400: bad request"))]
#[case::non_json(ErrorReply::Text(500, "boom"), Ok("status 500: boom"))]
#[case::empty(ErrorReply::Empty(404), Ok("status 404: "))]
#[case::redirect(ErrorReply::Text(302, "moved"), Ok("status 302: moved"))]
#[case::truncated(
    ErrorReply::Truncated(500),
    Err("status 500: response body unreadable: ")
)]
#[case::malformed_success(ErrorReply::Text(200, "not json"), Err(""))]
#[tokio::test]
async fn block_read_rejections_keep_status_and_body(
    backend_fixture: ScalewayBackend,
    #[case] reply: ErrorReply,
    #[case] expected: Result<&str, &str>,
) -> Result<()> {
    let server = sbs_server().expect("the SBS fixture should decode");
    let (result, _) = with_stub(backend_fixture, vec![reply.reply()], async |backend| {
        backend
            .verify_root_volume(&server, "zone", &sbs_plan())
            .await
            .map(drop)
    })
    .await?;
    let error = result.expect_err("a failed Block Storage read must fail");
    let ScalewayBackendError::BlockVolumeReadFailed {
        volume_id,
        zone,
        message,
    } = error
    else {
        panic!("expected BlockVolumeReadFailed, got {error:?}");
    };
    assert_eq!(volume_id, "vol-sbs-root-recorded");
    assert_eq!(zone, "zone");
    match expected {
        Ok(exact) => assert_eq!(message, exact),
        Err(prefix) => {
            let detail = message
                .strip_prefix(prefix)
                .expect("message must carry the expected prefix");
            assert!(!detail.is_empty(), "the read detail must not be empty");
        }
    }
    Ok(())
}

/// Scenario: read-style calls retain status, structured API detail and body.
///
/// Invariant: a structured body becomes `Api: type - message (status ...)`,
/// every other body uses the common `status ...: body` rendering, and a
/// truncated body reports a non-empty unreadable-body detail.
#[rstest]
#[case::structured(
    ErrorReply::Structured(403, r#"{"type":"denied","message":"no access"}"#),
    "Api: denied - no access (status 403)"
)]
#[case::non_json(ErrorReply::Text(400, "bad request"), "status 400: bad request")]
#[case::empty(ErrorReply::Empty(400), "status 400: ")]
#[case::server_error(ErrorReply::Text(500, "boom"), "status 500: boom")]
#[case::redirect(ErrorReply::Text(302, "moved"), "status 302: moved")]
#[tokio::test]
async fn read_style_rejections_keep_status_and_body(
    backend_fixture: ScalewayBackend,
    handle: InstanceHandle,
    #[case] reply: ErrorReply,
    #[case] expected: &str,
) -> Result<()> {
    let (result, _) = with_stub(backend_fixture, vec![reply.reply()], async |backend| {
        backend.get_instance(&handle).await.map(drop)
    })
    .await?;
    assert_eq!(
        result.expect_err("a rejection must fail the read"),
        ScalewayBackendError::Provider {
            message: expected.to_owned(),
        }
    );
    Ok(())
}

/// Scenario: a read-style call receives a truncated error body.
///
/// Invariant: the provider error names the status and an unreadable-body
/// detail rather than dropping the body.
#[rstest]
#[tokio::test]
async fn read_style_reports_an_unreadable_rejection_body(
    backend_fixture: ScalewayBackend,
    handle: InstanceHandle,
) -> Result<()> {
    let (result, _) = with_stub(
        backend_fixture,
        vec![truncated_error(500)],
        async |backend| backend.get_instance(&handle).await.map(drop),
    )
    .await?;
    let ScalewayBackendError::Provider { message } =
        result.expect_err("a truncated rejection must fail")
    else {
        panic!("expected Provider");
    };
    let detail = message
        .strip_prefix("status 500: response body unreadable: ")
        .expect("message must carry the status and unreadable-body prefix");
    assert!(!detail.is_empty(), "the read detail must not be empty");
    Ok(())
}
