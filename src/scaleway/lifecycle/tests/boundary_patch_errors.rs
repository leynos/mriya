//! Patch rejection status and body detail across the lifecycle boundary.
//!
//! Attach and detach PATCH rejections preserve the numeric status and either
//! the readable body or an explicit unreadable-body detail. These cases pin
//! the exact variant and message so a path that drops the body or status fails
//! here.

use anyhow::Result;
use rstest::rstest;

use super::{
    backend_fixture,
    boundary_errors::{ErrorReply, truncated_error},
    handle,
    http_stub::with_stub,
    volumes::local_root,
};
use crate::{
    backend::InstanceHandle,
    scaleway::{ScalewayBackend, ScalewayBackendError},
};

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
        PatchDirection::Detach => stubbed.detach_volume(&handle, "vol-cache", "proj").await,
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
        PatchDirection::Detach => backend.detach_volume(&handle, "vol-cache", "proj").await,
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
