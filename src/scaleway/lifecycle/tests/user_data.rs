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
