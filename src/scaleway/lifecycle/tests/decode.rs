//! Tests for the pure create-response decoder and its cleanup hand-off.
//!
//! Decoding is pure so every outcome can be produced from a byte slice; the
//! one side effect, deleting a server whose id survived an unreadable body,
//! is exercised separately through the loopback stub.

use anyhow::Result;
use rstest::rstest;

use super::{
    backend_fixture,
    http_stub::{Reply, only_request, with_stub},
};
use crate::{
    backend::InstanceRequest,
    scaleway::{
        ScalewayBackend,
        ScalewayBackendError,
        lifecycle::create_response::{DecodedCreate, decode_created_server},
    },
};

/// A minimal request naming the zone the cleanup delete must use.
fn request() -> InstanceRequest {
    InstanceRequest::builder()
        .image_label("image")
        .instance_type("type")
        .zone("zone")
        .project_id("proj")
        .architecture("x86_64")
        .build()
        .expect("a complete request should build")
}

/// A decode that produced no server, for assertions.
fn unreadable(decoded: DecodedCreate) -> (Option<String>, String) {
    match decoded {
        DecodedCreate::Unreadable { id, message } => (id, message),
        DecodedCreate::Server(server) => {
            panic!("expected an unreadable body, decoded server {}", server.id)
        }
    }
}

/// A complete body decodes into the server the create workflow needs.
#[test]
fn a_complete_body_decodes_to_a_server() {
    let decoded = decode_created_server(br#"{"server":{"id":"srv-1","state":"stopped"}}"#);

    match decoded {
        DecodedCreate::Server(server) => {
            assert_eq!(server.id, "srv-1");
            assert_eq!(server.state, "stopped");
        }
        DecodedCreate::Unreadable { message, .. } => {
            panic!("expected a decoded server, got: {message}")
        }
    }
}

/// A body with an unreadable field still exposes the identifier a cleanup
/// delete needs.
#[test]
fn an_unreadable_body_still_yields_its_id() {
    // `size` must be a number; the string makes the minimal model refuse the
    // body while leaving `server.id` readable.
    let decoded = decode_created_server(
        br#"{"server":{"id":"srv-2","state":"stopped",
             "volumes":{"0":{"id":"vol-1","size":"twenty"}}}}"#,
    );
    let (id, message) = unreadable(decoded);

    assert_eq!(id.as_deref(), Some("srv-2"));
    assert!(!message.is_empty(), "the decoding reason must be carried");
}

/// A body that is not JSON yields no identifier, so no delete is attempted.
#[test]
fn a_non_json_body_yields_no_id() {
    let (id, _) = unreadable(decode_created_server(b"<html>bad gateway</html>"));

    assert_eq!(id, None);
}

/// A JSON body without `server.id` yields no identifier either.
#[test]
fn a_body_without_an_id_yields_none() {
    let (id, _) = unreadable(decode_created_server(br#"{"server":{"state":"stopped"}}"#));

    assert_eq!(id, None);
}

/// Scenario: a 2xx body that cannot be decoded but still names its server.
///
/// Invariant: the cleanup issues the DELETE through the substitutable API base
/// and reports both the identifier and the decoding reason, so the operator
/// can see that the server was removed and why the create failed.
#[rstest]
#[tokio::test]
async fn cleanup_deletes_the_recoverable_server(backend_fixture: ScalewayBackend) -> Result<()> {
    let deleted = Reply {
        status: 204,
        body: String::new(),
    };

    let (result, requests) = with_stub(backend_fixture, vec![deleted], async |backend| {
        Ok::<_, ScalewayBackendError>(
            backend
                .clean_up_unreadable_create(&request(), "srv-9", "bad field")
                .await,
        )
    })
    .await?;

    let error = result.expect("cleanup reports the error through its return value");
    let ScalewayBackendError::CreateCleanupFailed { message, source } = &error else {
        panic!("expected a cleanup failure, got {error:?}");
    };
    assert!(message.contains("srv-9"), "{message}");
    assert!(message.contains("bad field"), "{message}");
    assert!(
        matches!(
            &**source,
            ScalewayBackendError::Provider { message: detail } if detail == "bad field"
        ),
        "the decoding failure must be preserved as the source: {source:?}"
    );

    let captured = only_request(&requests)?;
    assert!(captured.starts_with("DELETE "), "{captured}");
    Ok(())
}
