//! HTTP boundary for every Scaleway lifecycle request.
//!
//! URL construction, authentication, the per-request timeout, status checking
//! and error-body capture live here so every instance, image, catalogue,
//! volume and Block Storage call shares one substitutable boundary. The
//! endpoint bases are private to the backend so tests can point either API at
//! a loopback server without altering global environment variables.

use std::fmt;

use reqwest::{Method, RequestBuilder, Response};
use serde::{Deserialize, de::DeserializeOwned};

use super::create::CreatedServer;
use crate::{
    backend::InstanceHandle,
    scaleway::{ScalewayBackend, ScalewayBackendError, api_error::ApiErrorBody, types::Zone},
};

/// Response page from the list-servers call.
///
/// Servers are decoded with the same local model creation uses. The model
/// keeps volume entries raw until a caller selects the one it needs, so an
/// SBS root with a missing `name` or a null `size` still decodes.
///
/// # Examples
///
/// ```ignore
/// // Page 1 carries one server and page 2 is empty, which ends pagination.
/// {"servers": [{"id": "srv-1", "state": "running"}]}
/// {"servers": []}
/// ```
#[derive(Deserialize)]
struct ListInstancesResponse {
    /// Instances on this page; an empty list marks the end of pagination.
    servers: Vec<CreatedServer>,
}

/// Wrapper for the server object returned by a single-instance read.
#[derive(Deserialize)]
struct GetInstanceResponse {
    /// The instance as the provider reports it, in the minimal model the
    /// lifecycle reads.
    server: CreatedServer,
}

/// Whether a non-2xx response carried a readable body or a body-read failure.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) enum FailureBody {
    /// The response body decoded lossily as UTF-8 text.
    Readable(String),
    /// The body could not be read; this is the transport error description.
    Unreadable(String),
}

/// A non-2xx provider response, retaining the status and body detail.
///
/// The common rendering is `status {status}: {body}` for a readable body and
/// `status {status}: response body unreadable: {detail}` when the body could
/// not be read.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct ProviderFailure {
    /// HTTP status returned by the provider.
    pub(super) status: u16,
    /// Readable body text or the reason the body could not be read.
    pub(super) body: FailureBody,
}

impl ProviderFailure {
    /// Returns the body text when the response body was readable.
    pub(super) fn readable_body(&self) -> Option<&str> {
        match &self.body {
            FailureBody::Readable(text) => Some(text),
            FailureBody::Unreadable(_) => None,
        }
    }

    /// Decodes the provider's structured error body, when one is present.
    ///
    /// For example, a body shaped like `{"type":"denied","message":"no
    /// access"}` yields its structured fields, while a non-JSON body yields
    /// `None`.
    pub(super) fn api_error(&self) -> Option<ApiErrorBody> {
        self.readable_body()
            .and_then(|text| ApiErrorBody::parse(text.as_bytes()))
    }

    /// Renders the common `ProviderFailure` form used by callers without a
    /// more specific error variant.
    pub(super) fn render(&self) -> String {
        match &self.body {
            FailureBody::Readable(text) => format!("status {}: {text}", self.status),
            FailureBody::Unreadable(detail) => {
                format!("status {}: response body unreadable: {detail}", self.status)
            }
        }
    }

    /// Renders the message used by the attachment and detach variants, whose
    /// own `status` field carries the numeric HTTP status.
    pub(super) fn body_message(&self) -> String {
        match &self.body {
            FailureBody::Readable(text) => text.clone(),
            FailureBody::Unreadable(detail) => format!("response body unreadable: {detail}"),
        }
    }

    /// Maps this failure to a generic provider error.
    ///
    /// A structured error body becomes `Api: {type} - {message} (status
    /// {status})`; every other body uses [`Self::render`].
    pub(super) fn into_provider(self) -> ScalewayBackendError {
        let message = self
            .api_error()
            .and_then(|api| {
                api.structured().map(|(error_type, message)| {
                    format!("Api: {error_type} - {message} (status {})", self.status)
                })
            })
            .unwrap_or_else(|| self.render());
        ScalewayBackendError::Provider { message }
    }
}

impl fmt::Display for ProviderFailure {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.render())
    }
}

/// Why a checked request failed before a caller could consume a 2xx response.
#[derive(Debug)]
pub(super) enum ResponseError {
    /// The request did not produce a response.
    Transport(String),
    /// The provider answered with a non-2xx status.
    Status(ProviderFailure),
}

impl ResponseError {
    /// Maps a transport or status failure to a generic provider error.
    ///
    /// Transport failures retain the existing `Request:` prefix; status
    /// failures use [`ProviderFailure::into_provider`].
    pub(super) fn into_provider(self) -> ScalewayBackendError {
        match self {
            Self::Transport(detail) => ScalewayBackendError::Provider {
                message: format!("Request: {detail}"),
            },
            Self::Status(failure) => failure.into_provider(),
        }
    }
}

/// A 2xx response whose body could not be read.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct BodyReadFailure {
    /// Status of the response whose body read failed.
    pub(super) status: u16,
    /// Transport error description from the failed read.
    pub(super) detail: String,
}

impl BodyReadFailure {
    /// Maps a failed body read to a provider error with the `Request:` prefix
    /// and the response status.
    pub(super) fn into_provider(self) -> ScalewayBackendError {
        ScalewayBackendError::Provider {
            message: format!(
                "Request: status {}: response body unreadable: {}",
                self.status, self.detail
            ),
        }
    }
}

/// Maps a JSON decoding failure to a provider error.
pub(super) fn decode_error(error: &serde_json::Error) -> ScalewayBackendError {
    ScalewayBackendError::Provider {
        message: format!("Request: {error}"),
    }
}

/// Decodes JSON bytes without performing I/O.
///
/// Keeping this pure lets a caller parse the same bytes more than once, which
/// creation needs for `/server/id` recovery.
pub(super) fn decode_json<T: DeserializeOwned>(bytes: &[u8]) -> Result<T, serde_json::Error> {
    serde_json::from_slice(bytes)
}

/// Reads a response body, preserving bytes received before an interrupted
/// read so a create response can still expose a server identifier.
async fn read_chunks(mut response: Response) -> (Vec<u8>, Option<String>) {
    let mut body = Vec::new();
    loop {
        match response.chunk().await {
            Ok(Some(chunk)) => body.extend_from_slice(&chunk),
            Ok(None) => return (body, None),
            Err(error) => return (body, Some(error.to_string())),
        }
    }
}

/// Reads a 2xx response body, returning its bytes or a body-read failure.
///
/// The failure keeps the response status and the transport error text so a
/// caller can report a non-empty diagnostic.
pub(super) async fn read_body(response: Response) -> Result<Vec<u8>, BodyReadFailure> {
    let status = response.status().as_u16();
    let (bytes, error) = read_chunks(response).await;
    error.map_or(Ok(bytes), |detail| Err(BodyReadFailure { status, detail }))
}

/// Reads a create response body, keeping every byte received before a failed
/// read.
///
/// Creation needs those partial bytes because they may already name a server
/// that must be cleaned up even though the body read did not complete.
pub(super) async fn read_body_keeping_partial(response: Response) -> (Vec<u8>, Option<String>) {
    read_chunks(response).await
}

/// Sends a request through the shared boundary and gates on its status.
///
/// Transport failures keep the `reqwest` error text. Any non-2xx status,
/// including a final 3xx, is read once into a [`ProviderFailure`]. A 2xx
/// response is returned unread so each operation can apply its own success
/// body policy.
pub(super) async fn checked_response(request: RequestBuilder) -> Result<Response, ResponseError> {
    let response = request
        .send()
        .await
        .map_err(|error| ResponseError::Transport(error.to_string()))?;
    let status = response.status();
    if status.is_success() {
        return Ok(response);
    }

    let (bytes, error) = read_chunks(response).await;
    let body = error.map_or_else(
        || FailureBody::Readable(String::from_utf8_lossy(&bytes).into_owned()),
        FailureBody::Unreadable,
    );
    Err(ResponseError::Status(ProviderFailure {
        status: status.as_u16(),
        body,
    }))
}

/// Joins a configurable API base and a path suffix with exactly one slash.
///
/// For example, `https://api.scaleway.com/instance/v1/` and
/// `zones/zone/servers` yield `https://api.scaleway.com/instance/v1/zones/zone/servers`.
pub(super) fn join_url(base: &str, suffix: &str) -> String {
    format!(
        "{}/{}",
        base.trim_end_matches('/'),
        suffix.trim_start_matches('/'),
    )
}

impl ScalewayBackend {
    /// Builds an Instances API URL from the configurable base and `suffix`.
    ///
    /// For example, a suffix `zones/zone/servers` yields
    /// `{instance_api_base}/zones/zone/servers`.
    pub(super) fn instance_url(&self, suffix: &str) -> String {
        join_url(&self.instance_api_base, suffix)
    }

    /// Builds a Block Storage API URL from the configurable base and `suffix`.
    ///
    /// For example, a suffix `zones/zone/volumes/vol-1` yields
    /// `{block_api_base}/zones/zone/volumes/vol-1`.
    pub(super) fn block_url(&self, suffix: &str) -> String {
        join_url(&self.block_api_base, suffix)
    }

    /// Builds a request with the provider token and per-request timeout.
    ///
    /// The timeout is applied on every request, including when the shared
    /// client fell back to an unconfigured client, and covers body reads as
    /// documented by `reqwest` 0.12.
    pub(super) fn request(&self, method: Method, url: &str) -> RequestBuilder {
        super::HTTP_CLIENT
            .request(method, url)
            .header("X-Auth-Token", &self.config.secret_key)
            .timeout(super::HTTP_TIMEOUT)
    }

    /// Reads one instance through the substitutable HTTP boundary.
    ///
    /// For example, a `{"server": {...}}` response yields that server, while a
    /// provider denial becomes a `ScalewayBackendError::Provider` error.
    pub(in crate::scaleway) async fn get_instance(
        &self,
        handle: &InstanceHandle,
    ) -> Result<CreatedServer, ScalewayBackendError> {
        let url = self.instance_url(&format!("/zones/{}/servers/{}", handle.zone, handle.id));
        let response = checked_response(self.request(Method::GET, &url))
            .await
            .map_err(ResponseError::into_provider)?;
        let bytes = read_body(response)
            .await
            .map_err(BodyReadFailure::into_provider)?;
        decode_json::<GetInstanceResponse>(&bytes)
            .map(|body| body.server)
            .map_err(|error| decode_error(&error))
    }

    /// Lists the selected instance using the provider's pagination contract.
    ///
    /// For example, one matching server on page 1 followed by an empty page 2
    /// yields that server; an empty first page yields `None`.
    pub(in crate::scaleway) async fn list_instance(
        &self,
        handle: &InstanceHandle,
    ) -> Result<Option<CreatedServer>, ScalewayBackendError> {
        let url = self.instance_url(&format!("/zones/{}/servers", handle.zone));
        let mut page = 1_u64;
        let mut last_server = None;
        loop {
            let response = checked_response(
                self.request(Method::GET, &url)
                    .query(&[("servers", handle.id.as_str()), ("per_page", "1")])
                    .query(&[("page", page)]),
            )
            .await
            .map_err(ResponseError::into_provider)?;
            let bytes = read_body(response)
                .await
                .map_err(BodyReadFailure::into_provider)?;
            let mut result = decode_json::<ListInstancesResponse>(&bytes)
                .map_err(|error| decode_error(&error))?;
            if result.servers.is_empty() {
                return Ok(last_server);
            }
            last_server = result.servers.pop();
            page += 1;
        }
    }

    /// Deletes an instance before the caller polls for its disappearance.
    ///
    /// For example, a successful 204 response returns `Ok(())` without reading
    /// the body; a provider client error is returned before teardown polling
    /// starts.
    pub(in crate::scaleway) async fn delete_instance(
        &self,
        handle: &InstanceHandle,
    ) -> Result<(), ScalewayBackendError> {
        let url = self.instance_url(&format!("/zones/{}/servers/{}", handle.zone, handle.id));
        checked_response(self.request(Method::DELETE, &url))
            .await
            .map_err(ResponseError::into_provider)?;
        Ok(())
    }

    /// Issues a lifecycle action through the substitutable HTTP boundary.
    ///
    /// For example, a successful power-off response returns `Ok(())`, while an
    /// API error retains its provider message and status.
    pub(in crate::scaleway) async fn send_instance_action(
        &self,
        handle: &InstanceHandle,
        action: &str,
    ) -> Result<(), ScalewayBackendError> {
        let url = self.instance_url(&format!(
            "/zones/{}/servers/{}/action",
            handle.zone, handle.id
        ));
        checked_response(
            self.request(Method::POST, &url)
                .json(&serde_json::json!({"action": action})),
        )
        .await
        .map_err(ResponseError::into_provider)?;
        Ok(())
    }

    /// Issues a power-on action through the same substitutable HTTP boundary.
    ///
    /// For example, a successful action response returns `Ok(())`, while an
    /// API error retains its provider message and status.
    pub(in crate::scaleway) async fn power_on_instance(
        &self,
        zone: &Zone,
        instance_id: &str,
    ) -> Result<(), ScalewayBackendError> {
        let handle = InstanceHandle {
            id: instance_id.to_owned(),
            zone: zone.as_str().to_owned(),
            boot_volume: None,
            provisioned: None,
        };
        self.send_instance_action(&handle, "poweron").await
    }
}
