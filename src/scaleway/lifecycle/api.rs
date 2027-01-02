//! HTTP support for Mriya's direct Scaleway requests.
//!
//! `lifecycle/http.rs` owns the shared request builder and error-detail
//! helpers, while this module classifies direct ownership requests: 401 and
//! 403 become `AccessDenied`, 404 becomes `NotFound`, and other statuses
//! become `Provider`. Base URLs are fields on the backend so a test can point
//! the lifecycle at a loopback server, and every request is bounded by the
//! shared per-request timeout. Bounded paginated listings live in
//! `lifecycle/http_bounded.rs`.

use std::{fmt, future::Future};

use tokio::time::Instant;

use super::deadline::has_expired;

/// A provider operation name, used to label diagnostics.
///
/// The name is static by construction, so an error can carry it without
/// allocating and a caller cannot accidentally pass a body as the label.
#[derive(Clone, Copy, Debug)]
pub(in crate::scaleway) struct Operation(pub(in crate::scaleway) &'static str);

impl Operation {
    /// Returns the operation name.
    #[must_use]
    pub(in crate::scaleway) const fn as_str(self) -> &'static str { self.0 }
}

impl fmt::Display for Operation {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result { formatter.write_str(self.0) }
}

/// A paginated listing's zone, project, and optional tag filter.
#[derive(Clone, Copy, Debug)]
pub(in crate::scaleway) struct ListQuery<'a> {
    /// Zone the listing is scoped to.
    pub(in crate::scaleway) zone: &'a str,
    /// Project the listing is scoped to.
    pub(in crate::scaleway) project_id: &'a str,
    /// Optional tag every returned item must carry.
    pub(in crate::scaleway) tag: Option<&'a str>,
}

/// Number of items requested per list page.
pub(in crate::scaleway) const LIST_PAGE_SIZE: u32 = 100;

/// Safety bound on pagination, so a provider that ignores `page` cannot make a
/// listing loop forever.
pub(in crate::scaleway) const MAX_LIST_PAGES: u32 = 100;

/// Collects pages until the provider returns an empty page.
///
/// The bound exists so a provider that ignores `page` cannot loop forever. One
/// terminal probe follows the last permitted populated page, which lets a
/// listing whose final content page is the bound itself still end normally.
///
/// # Errors
///
/// Returns the first page failure, and a provider error when the listing does
/// not terminate within [`MAX_LIST_PAGES`].
pub(in crate::scaleway) async fn collect_pages<T, F, Fut>(
    operation: Operation,
    fetch: F,
) -> Result<Vec<T>, ScalewayBackendError>
where
    F: FnMut(u32) -> Fut,
    Fut: Future<Output = Result<Vec<T>, ScalewayBackendError>>,
{
    // No deadline means the helper cannot return `None`; a provider error or
    // termination failure still propagates exactly as before.
    Ok(collect_pages_until(operation, None, fetch)
        .await?
        .unwrap_or_default())
}

/// Collects pages until an empty page or `deadline`, rejecting late results.
///
/// The deadline is enforced inside the pagination loop rather than by wrapping
/// the whole listing in `timeout_at`: Tokio polls a timeout's inner future
/// before its timer, so a page ready at or after expiry could otherwise be
/// accepted and start another page in the same poll. The loop checks the
/// deadline before every page fetch, after every await (including a ready
/// result), and therefore before the next page starts.
///
/// Returns `Ok(None)` when the deadline closed before a complete listing was
/// observed; a timely listing error still propagates unchanged.
pub(in crate::scaleway) async fn collect_pages_before<T, F, Fut>(
    operation: Operation,
    deadline: Instant,
    fetch: F,
) -> Result<Option<Vec<T>>, ScalewayBackendError>
where
    F: FnMut(u32) -> Fut,
    Fut: Future<Output = Result<Vec<T>, ScalewayBackendError>>,
{
    collect_pages_until(operation, Some(deadline), fetch).await
}

/// The shared pagination loop, optionally bounded by `deadline`.
pub(in crate::scaleway) async fn collect_pages_until<T, F, Fut>(
    operation: Operation,
    deadline: Option<Instant>,
    mut fetch: F,
) -> Result<Option<Vec<T>>, ScalewayBackendError>
where
    F: FnMut(u32) -> Fut,
    Fut: Future<Output = Result<Vec<T>, ScalewayBackendError>>,
{
    let mut page = 1;
    let mut items = Vec::new();
    loop {
        let Some(batch) = fetch_page_before(page, deadline, &mut fetch).await? else {
            return Ok(None);
        };
        if batch.is_empty() {
            return Ok(Some(items));
        }
        items.extend(batch);
        page += 1;
        if page > MAX_LIST_PAGES + 1 {
            return Err(ScalewayBackendError::Provider {
                message: format!("{operation} did not terminate after {MAX_LIST_PAGES} pages"),
            });
        }
    }
}

/// Fetches one page, returning `None` when `deadline` has expired.
///
/// `timeout_at` polls the inner future first, so a result that became ready at
/// or after expiry is rejected by the post-await check instead of being
/// accepted.
async fn fetch_page_before<T, F, Fut>(
    page: u32,
    deadline: Option<Instant>,
    fetch: &mut F,
) -> Result<Option<Vec<T>>, ScalewayBackendError>
where
    F: FnMut(u32) -> Fut,
    Fut: Future<Output = Result<Vec<T>, ScalewayBackendError>>,
{
    let Some(limit) = deadline else {
        return fetch(page).await.map(Some);
    };
    if has_expired(limit) {
        return Ok(None);
    }
    let result = tokio::time::timeout_at(limit, fetch(page)).await.ok();
    if has_expired(limit) {
        return Ok(None);
    }
    let Some(batch) = result else {
        return Ok(None);
    };
    batch.map(Some)
}

use reqwest::{RequestBuilder, Response, StatusCode};
use serde::de::DeserializeOwned;

use super::super::{ScalewayBackend, ScalewayBackendError, api_error::ApiErrorBody};

/// Adds the operation name to a transport-level request failure.
///
/// For example, a connection timeout names the operation before
/// `Request: <cause>`, so a report can say which call failed.
pub(in crate::scaleway) fn request_error(
    operation: Operation,
    error: &reqwest::Error,
) -> ScalewayBackendError {
    ScalewayBackendError::Provider {
        message: format!("{operation}: Request: {error}"),
    }
}

/// Extracts the provider's own message from a response body.
///
/// For example, `{"type":"denied","message":"no access"}` yields
/// `denied - no access`, while a non-JSON body is returned trimmed.
pub(in crate::scaleway) fn provider_message(body: &[u8]) -> String {
    ApiErrorBody::parse(body).map_or_else(
        || String::from_utf8_lossy(body).trim().to_owned(),
        |error| match error.structured() {
            Some((error_type, message)) => format!("{error_type} - {message}"),
            None => String::from_utf8_lossy(body).trim().to_owned(),
        },
    )
}

/// Maps a non-success response to the backend error that describes it.
///
/// For example, a 404 becomes [`ScalewayBackendError::NotFound`], a 403
/// becomes [`ScalewayBackendError::AccessDenied`], and any other status
/// becomes a [`ScalewayBackendError::Provider`] naming the operation and
/// status.
pub(in crate::scaleway) fn classify_error(
    operation: Operation,
    status: StatusCode,
    body: &[u8],
) -> ScalewayBackendError {
    let message = provider_message(body);
    match status.as_u16() {
        401 | 403 => ScalewayBackendError::AccessDenied {
            operation: operation.as_str().to_owned(),
            status: status.as_u16(),
            message,
        },
        404 => ScalewayBackendError::NotFound {
            operation: operation.as_str().to_owned(),
            message,
        },
        _ => ScalewayBackendError::Provider {
            message: format!(
                "{operation} failed with HTTP {}: {message}",
                status.as_u16()
            ),
        },
    }
}

/// Sends `request`, mapping a non-success status through [`classify_error`].
///
/// # Errors
///
/// Returns a transport [`ScalewayBackendError::Provider`] when no response
/// arrives, and the classified error for a non-success status.
pub(in crate::scaleway) async fn checked_response(
    operation: Operation,
    request: RequestBuilder,
) -> Result<Response, ScalewayBackendError> {
    let response = request
        .send()
        .await
        .map_err(|error| request_error(operation, &error))?;

    let status = response.status();
    if status.is_success() {
        return Ok(response);
    }

    // Keep the status even when the body cannot be read; the read failure is
    // added to the provider message instead of replacing the classification.
    let body = response
        .text()
        .await
        .unwrap_or_else(|error| format!("response body could not be read: {error}"));
    Err(classify_error(operation, status, body.as_bytes()))
}

/// Sends `request` and decodes a successful JSON response.
///
/// # Errors
///
/// Returns the same failures as [`checked_response`], and a provider error
/// when a successful body cannot be decoded.
pub(in crate::scaleway) async fn checked_json<T: DeserializeOwned>(
    operation: Operation,
    request: RequestBuilder,
) -> Result<T, ScalewayBackendError> {
    let response = checked_response(operation, request).await?;
    response
        .json::<T>()
        .await
        .map_err(|error| request_error(operation, &error))
}

impl ScalewayBackend {
    /// Builds an Instances API URL for `zone` and a path suffix.
    pub(in crate::scaleway) fn instance_zone_url(&self, zone: &str, suffix: &str) -> String {
        super::http::join_url(&self.instance_api_base, &format!("/zones/{zone}/{suffix}"))
    }

    /// Builds a Block Storage API URL for `zone` and a path suffix.
    pub(in crate::scaleway) fn block_zone_url(&self, zone: &str, suffix: &str) -> String {
        super::http::join_url(&self.block_api_base, &format!("/zones/{zone}/{suffix}"))
    }

    /// Adds the authentication header every provider call needs.
    pub(in crate::scaleway) fn authorized(&self, request: RequestBuilder) -> RequestBuilder {
        request
            .header("X-Auth-Token", &self.config.secret_key)
            .timeout(self.request_timeout())
    }
}

#[cfg(test)]
mod tests {
    //! Exercises error classification and the request budget.

    use std::time::Duration;

    use reqwest::StatusCode;
    use tokio::net::TcpListener;

    use super::{Operation, checked_response, classify_error};
    use crate::scaleway::ScalewayBackendError;

    #[test]
    fn a_denied_response_is_classified_as_access_denied() {
        let error = classify_error(
            Operation("delete server"),
            StatusCode::FORBIDDEN,
            r#"{"type":"denied","message":"no access"}"#.as_bytes(),
        );
        assert_eq!(
            error,
            ScalewayBackendError::AccessDenied {
                operation: String::from("delete server"),
                status: 403,
                message: String::from("denied - no access"),
            }
        );
    }

    #[test]
    fn a_not_found_response_is_classified_as_not_found() {
        let error = classify_error(Operation("get volume"), StatusCode::NOT_FOUND, b"missing");
        assert_eq!(
            error,
            ScalewayBackendError::NotFound {
                operation: String::from("get volume"),
                message: String::from("missing"),
            }
        );
    }

    #[test]
    fn an_unexpected_status_keeps_the_provider_message() {
        let error = classify_error(
            Operation("create server"),
            StatusCode::BAD_REQUEST,
            b"bad request",
        );
        assert!(
            matches!(
                error,
                ScalewayBackendError::Provider { ref message }
                    if message.contains("400") && message.contains("bad request")
            ),
            "{error:?}"
        );
    }

    /// Ensures the production request builder applies the remaining work
    /// budget to a request with an unconfigured client.
    #[tokio::test]
    async fn authorized_request_applies_the_short_work_budget() {
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("test listener should bind to a loopback port");
        let address = listener
            .local_addr()
            .expect("test listener should expose its local address");
        let mut backend = crate::scaleway::lifecycle::tests::backend_fixture();
        backend.instance_api_base = format!("http://{address}");
        backend.block_api_base = format!("http://{address}");
        let control = crate::run_control::RunControl::with_deadline(
            std::time::Instant::now() + Duration::from_secs(2),
        );
        backend = backend.with_run_control(control);
        let mut request_task = tokio::spawn(async move {
            let client = reqwest::Client::builder()
                .build()
                .expect("the unconfigured test client should build");
            checked_response(
                Operation("probe"),
                backend.authorized(client.get(format!("http://{address}/"))),
            )
            .await
        });

        let (server_stream, _) = tokio::time::timeout(Duration::from_secs(2), listener.accept())
            .await
            .expect("request should reach the local listener before the real deadline")
            .expect("listener should accept the request");
        tokio::time::pause();
        tokio::time::advance(Duration::from_secs(3)).await;

        let request_result =
            match tokio::time::timeout(Duration::from_secs(1), &mut request_task).await {
                Ok(Ok(result)) => result,
                Ok(Err(error)) => panic!("request task should not panic: {error}"),
                Err(_) => {
                    request_task.abort();
                    drop(request_task.await);
                    panic!("request should return after its configured deadline");
                }
            };
        assert!(
            matches!(
                &request_result,
                Err(ScalewayBackendError::Provider { message })
                    if message.contains("Request:")
            ),
            "expected a request provider error after the deadline: {request_result:?}"
        );
        drop(server_stream);
    }
}
