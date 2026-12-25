//! Unit tests for the shared Scaleway lifecycle HTTP boundary.
//!
//! Exercises URL joining, error rendering and request budgets.

use std::time::Duration;

use proptest::prelude::*;
use reqwest::Method;
use rstest::rstest;
use tokio::net::TcpListener;

use super::super::http::{
    BodyReadFailure,
    FailureBody,
    ProviderFailure,
    checked_response,
    join_url,
};
use crate::{
    ScalewayConfig,
    scaleway::{ScalewayBackend, ScalewayBackendError, lifecycle::HTTP_TIMEOUT},
};

/// Joins base and suffix with exactly one slash in every combination.
#[rstest]
#[case::plain(
    "https://api.scaleway.com/instance/v1",
    "zones/zone/servers",
    "https://api.scaleway.com/instance/v1/zones/zone/servers"
)]
#[case::trailing_base(
    "https://api.scaleway.com/instance/v1/",
    "zones/zone/servers",
    "https://api.scaleway.com/instance/v1/zones/zone/servers"
)]
#[case::leading_suffix(
    "https://api.scaleway.com/instance/v1",
    "/zones/zone/servers",
    "https://api.scaleway.com/instance/v1/zones/zone/servers"
)]
#[case::both(
    "https://api.scaleway.com/instance/v1/",
    "/zones/zone/servers",
    "https://api.scaleway.com/instance/v1/zones/zone/servers"
)]
fn joins_urls_with_one_slash(#[case] base: &str, #[case] suffix: &str, #[case] expected: &str) {
    assert_eq!(join_url(base, suffix), expected);
}

proptest! {
    /// The join rule holds across generated bases and suffixes, including runs
    /// of slashes: the result starts with the trimmed base, ends with the
    /// trimmed suffix and keeps a single `/` between them.
    #[test]
    fn join_keeps_one_slash_between_base_and_suffix(
        base in "[^/]{0,8}/{0,3}",
        suffix in "/{0,3}[^/]{0,8}",
    ) {
        let trimmed_base = base.trim_end_matches('/');
        let trimmed_suffix = suffix.trim_start_matches('/');
        let joined = join_url(&base, &suffix);
        prop_assert!(joined.starts_with(trimmed_base));
        prop_assert!(joined.ends_with(trimmed_suffix));
        let middle = joined
            .strip_prefix(trimmed_base)
            .and_then(|rest| rest.strip_suffix(trimmed_suffix));
        prop_assert_eq!(middle, Some("/"));
    }
}

/// The common rendering carries status and body or the unreadable detail.
#[rstest]
#[case::readable(FailureBody::Readable(String::from("boom")), "status 503: boom")]
#[case::unreadable(
    FailureBody::Unreadable(String::from("connection reset")),
    "status 503: response body unreadable: connection reset"
)]
fn provider_failure_renders_status_and_body(#[case] body: FailureBody, #[case] expected: &str) {
    let failure = ProviderFailure { status: 503, body };
    assert_eq!(failure.render(), expected);
}

/// A structured error becomes the API rendering with the status appended.
#[test]
fn structured_failure_renders_as_api_error() {
    let failure = ProviderFailure {
        status: 403,
        body: FailureBody::Readable(String::from(r#"{"type":"denied","message":"no access"}"#)),
    };
    assert_eq!(
        failure.into_provider(),
        ScalewayBackendError::Provider {
            message: String::from("Api: denied - no access (status 403)"),
        }
    );
}

/// An unreadable 2xx body keeps its status and the body-read detail.
#[test]
fn body_read_failure_names_status_and_detail() {
    let error = BodyReadFailure {
        status: 201,
        detail: String::from("connection reset"),
    }
    .into_provider();
    assert_eq!(
        error,
        ScalewayBackendError::Provider {
            message: String::from(
                "Request: status 201: response body unreadable: connection reset"
            ),
        }
    );
}

/// The request builder itself applies the shared deadline and token, so the
/// per-request timeout does not depend on the client's own timeout.
#[test]
fn request_builder_carries_the_shared_deadline_and_token() {
    let backend = timeout_backend("127.0.0.1:0".parse().expect("loopback address"));
    let request = backend
        .request(Method::GET, "http://127.0.0.1:0/")
        .build()
        .expect("a valid URL should build a request");
    assert_eq!(request.timeout(), Some(&HTTP_TIMEOUT));
    assert_eq!(
        request
            .headers()
            .get("X-Auth-Token")
            .and_then(|value| value.to_str().ok()),
        Some("dummy")
    );
}

/// A backend with a loopback base used by the timeout test.
fn timeout_backend(address: std::net::SocketAddr) -> ScalewayBackend {
    let mut backend = ScalewayBackend::new(ScalewayConfig {
        access_key: None,
        secret_key: String::from("dummy"),
        default_organization_id: None,
        default_project_id: String::from("proj"),
        default_zone: String::from("zone"),
        default_instance_type: String::from("type"),
        default_image: String::from("img"),
        default_architecture: String::from("x86_64"),
        default_volume_id: None,
        boot_volume_type: None,
        boot_volume_size_gb: None,
        cloud_init_user_data: None,
        cloud_init_user_data_file: None,
        max_lifetime_minutes: 120,
    })
    .expect("valid configuration should build a backend");
    backend.instance_api_base = format!("http://{address}/instance/v1");
    backend
}

/// Ensures a request built through the boundary returns at its deadline if
/// no response arrives.
#[tokio::test]
async fn request_builder_applies_deadline_without_response() {
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("test listener should bind to a loopback port");
    let address = listener
        .local_addr()
        .expect("test listener should expose its local address");
    let backend = timeout_backend(address);
    let request = backend.request(Method::GET, &format!("http://{address}/"));
    let mut request_task = tokio::spawn(async move { checked_response(request).await });

    let (server_stream, _) = tokio::time::timeout(Duration::from_secs(2), listener.accept())
        .await
        .expect("request should reach the local listener before the real deadline")
        .expect("listener should accept the request");
    tokio::time::pause();
    tokio::time::advance(HTTP_TIMEOUT + Duration::from_secs(1)).await;

    let request_result = match tokio::time::timeout(Duration::from_secs(1), &mut request_task).await
    {
        Ok(Ok(result)) => result,
        Ok(Err(error)) => panic!("request task should not panic: {error}"),
        Err(_) => {
            request_task.abort();
            drop(request_task.await);
            panic!("request should return after its configured deadline");
        }
    };
    let error = request_result
        .expect_err("an unanswered request should fail")
        .into_provider();
    assert!(
        matches!(
            &error,
            ScalewayBackendError::Provider { message }
                if message.starts_with("Request:")
        ),
        "expected a request provider error after the deadline: {error:?}"
    );
    drop(server_stream);
}
