//! The cleanup hand-off for a create response that cannot be decoded.
//!
//! Decoding itself is pure and tested in `decode.rs`; this module exercises the
//! one side effect safety requires: deleting a server whose identifier survived
//! an unreadable body, at the request zone, with the allocation identity kept
//! as structured error fields.

use anyhow::Result;
use rstest::rstest;

use super::{
    backend_fixture,
    decode::request,
    http_stub::{Reply, only_request, with_stub},
};
use crate::scaleway::{ScalewayBackend, ScalewayBackendError, UnreadableCreateResponseDetails};

/// Scenario: a 2xx body that cannot be decoded but still names its server.
///
/// Invariant: the cleanup issues the DELETE at the request zone, and the
/// returned variant carries the identifier, the zone, the decoding reason and
/// the decoding failure as its source, so a caller can still find the server.
#[rstest]
#[case::successful_delete(204, None)]
#[case::failed_delete(500, Some("provider error: status 500: "))]
#[tokio::test]
async fn cleanup_deletes_the_recoverable_server(
    backend_fixture: ScalewayBackend,
    #[case] status: u16,
    #[case] expected_teardown: Option<&str>,
) -> Result<()> {
    let deleted = Reply::new(
        status,
        if status == 500 {
            String::from(r#"{"message":"boom"}"#)
        } else {
            String::new()
        },
    );

    let (result, requests) = with_stub(backend_fixture, vec![deleted], async |backend| {
        Ok::<_, ScalewayBackendError>(
            backend
                .clean_up_unreadable_create(&request(), "srv-9", "bad field")
                .await,
        )
    })
    .await?;

    let error = result.expect("cleanup reports the error through its return value");
    let ScalewayBackendError::UnreadableCreateResponse(details) = &error else {
        panic!("expected an unreadable-response failure, got {error:?}");
    };
    let UnreadableCreateResponseDetails {
        server_id,
        zone,
        message,
        teardown_failure,
        source,
    } = &**details;
    assert_eq!(server_id, "srv-9");
    assert_eq!(zone, "zone");
    assert_eq!(message, "bad field");
    assert_eq!(teardown_failure.is_some(), expected_teardown.is_some());
    if let (Some(prefix), Some(failure)) = (expected_teardown, teardown_failure) {
        assert!(
            failure.starts_with(prefix),
            "unexpected teardown failure: {failure}"
        );
    }
    assert!(
        matches!(
            &**source,
            ScalewayBackendError::Provider { message: detail } if detail == "bad field"
        ),
        "the decoding failure must be preserved as the source: {source:?}"
    );

    let captured = only_request(&requests)?;
    assert!(
        captured.starts_with("DELETE /instance/v1/zones/zone/servers/srv-9 "),
        "{captured}"
    );
    Ok(())
}
