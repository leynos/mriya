//! Tests for the separate cloud-init user-data upload.
//!
//! The create endpoint rejects `cloud_init`, so the payload travels through
//! the user-data endpoint instead. These cases pin the method, path, token,
//! content type, and verbatim body the provider expects, and check that a
//! rejection names the instance rather than looking like a create failure.

use anyhow::Result;
use rstest::rstest;

use super::{
    backend_fixture,
    handle,
    http_stub::{CapturedRequest, Reply, RequestHeader, only_request, request_url, with_stub},
};
use crate::{
    backend::InstanceHandle,
    scaleway::{ScalewayBackend, ScalewayBackendError},
};

/// A cloud-config payload whose line breaks and indentation must survive.
const USER_DATA: &str = "#cloud-config\npackages:\n  - jq\n";

/// The empty 2xx response the endpoint documents.
fn accepted() -> Reply {
    Reply {
        status: 204,
        body: String::new(),
    }
}

/// A provider rejection carrying a JSON message.
fn rejected() -> Reply {
    Reply {
        status: 400,
        body: String::from(r#"{"message":"invalid user data"}"#),
    }
}

/// Scenario: uploading user-data to a created instance.
///
/// Invariant: the PATCH targets the instance's `cloud-init` key on the
/// substitutable base, authenticates, declares plain text, and sends the
/// payload verbatim, so cloud-init receives the script the caller wrote.
#[rstest]
#[tokio::test]
async fn upload_patches_raw_user_data(
    backend_fixture: ScalewayBackend,
    handle: InstanceHandle,
) -> Result<()> {
    let (result, requests) = with_stub(backend_fixture, vec![accepted()], async |backend| {
        backend.set_cloud_init_user_data(&handle, USER_DATA).await
    })
    .await?;
    result?;

    let request = only_request(&requests)?;
    assert!(request.starts_with("PATCH "), "{request}");
    assert_eq!(
        request_url(request)?.path(),
        "/instance/v1/zones/zone/servers/id/user_data/cloud-init"
    );
    assert_eq!(
        CapturedRequest(request).header(RequestHeader::AuthToken),
        Some("dummy")
    );
    assert_eq!(
        CapturedRequest(request).header(RequestHeader::ContentType),
        Some("text/plain")
    );
    assert_eq!(CapturedRequest(request).raw_body()?, USER_DATA);
    Ok(())
}

/// Scenario: the provider rejects the user-data upload.
///
/// Invariant: the failure is `UserDataFailed`, names the instance, and carries
/// the provider's response text, so an operator can tell this apart from a
/// rejected create.
#[rstest]
#[tokio::test]
async fn upload_reports_a_provider_rejection(
    backend_fixture: ScalewayBackend,
    handle: InstanceHandle,
) -> Result<()> {
    let (result, requests) = with_stub(backend_fixture, vec![rejected()], async |backend| {
        backend.set_cloud_init_user_data(&handle, USER_DATA).await
    })
    .await?;

    let error = result.expect_err("a rejected upload must fail");
    assert_eq!(
        error,
        ScalewayBackendError::UserDataFailed {
            instance_id: String::from("id"),
            message: String::from(r#"{"message":"invalid user data"}"#),
        }
    );
    assert!(only_request(&requests)?.starts_with("PATCH "));
    Ok(())
}

/// Scenario: the provider rejects the upload with no response body.
///
/// Invariant: the error still names the instance and reports the HTTP status,
/// so an empty body does not produce an uninformative message.
#[rstest]
#[tokio::test]
async fn upload_reports_an_empty_rejection(
    backend_fixture: ScalewayBackend,
    handle: InstanceHandle,
) -> Result<()> {
    let empty = Reply {
        status: 400,
        body: String::new(),
    };
    let (result, _) = with_stub(backend_fixture, vec![empty], async |backend| {
        backend.set_cloud_init_user_data(&handle, USER_DATA).await
    })
    .await?;

    let error = result.expect_err("an empty rejection must fail");
    let ScalewayBackendError::UserDataFailed {
        instance_id,
        message,
    } = error
    else {
        panic!("expected UserDataFailed, got {error:?}");
    };
    assert_eq!(instance_id, "id");
    assert!(message.contains("400"), "{message}");
    Ok(())
}

/// Scenario: the upload request cannot reach the provider.
///
/// Invariant: a transport failure maps to `Provider`, not `UserDataFailed`,
/// because no provider response was received.
#[rstest]
#[tokio::test]
async fn upload_reports_a_transport_failure(
    mut backend_fixture: ScalewayBackend,
    handle: InstanceHandle,
) -> Result<()> {
    use tokio::net::TcpListener;

    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let address = listener.local_addr()?;
    let closer = tokio::spawn(async move {
        // Accept once so the client connects, then drop the socket without a
        // response so the request fails at the transport layer.
        let _connection = listener.accept().await;
    });
    backend_fixture.instance_api_base = format!("http://{address}/instance/v1");

    let error = backend_fixture
        .set_cloud_init_user_data(&handle, USER_DATA)
        .await
        .expect_err("a closed connection must fail the upload");
    assert!(
        matches!(error, ScalewayBackendError::Provider { .. }),
        "{error:?}"
    );
    closer.await?;
    Ok(())
}
