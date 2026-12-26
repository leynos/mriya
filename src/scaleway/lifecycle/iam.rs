//! HTTP boundary for the Scaleway IAM SSH-key listing.
//!
//! The pre-allocation `project-key` gate needs to know whether the project has
//! at least one enabled SSH key. The IAM API is the only documented source for
//! that fact, and it is a separate service from the Instances API, so it has
//! its own injectable base URL. Every request still travels through the shared
//! lifecycle HTTP boundary: the backend's request builder applies the token and
//! per-request timeout, and `checked_response` captures non-2xx statuses and
//! bodies once. The listing deliberately decodes only the `disabled` flag and
//! the `total_count`; the public key material is ignored by serde, so it cannot
//! reach an error message, a log line, or a `Debug` rendering.

use reqwest::Method;
use serde::Deserialize;

use super::http::{
    ProviderFailure,
    ResponseError,
    checked_response,
    decode_json,
    join_url,
    read_body,
};
use crate::{backend::ProjectKeyUnknownCause, scaleway::ScalewayBackend};

/// Path of the IAM SSH-key listing endpoint, below `iam_api_base`.
const SSH_KEYS_PATH: &str = "/iam/v1alpha1/ssh-keys";
/// Maximum number of keys requested per page.
pub(in crate::scaleway) const PAGE_SIZE: u32 = 100;
/// Longest provider message kept in a reason, so a huge error body cannot
/// bloat a diagnostic.
const MAX_MESSAGE_CHARS: usize = 400;

/// One SSH key entry, reduced to the flag the gate needs.
///
/// Every other field the provider returns, including `public_key` and
/// `fingerprint`, is intentionally not decoded.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq)]
pub(in crate::scaleway) struct ProjectSshKey {
    /// Whether the key is disabled in the IAM console.
    #[serde(default)]
    pub(in crate::scaleway) disabled: bool,
}

/// One page of the IAM SSH-key listing.
///
/// Deserialization requires at least one listing field: the provider's schema
/// declares neither field as required, so an omitted `ssh_keys` or
/// `total_count` keeps its empty default, but a JSON object that carries
/// neither field is not a listing at all. That rejects an error envelope
/// returned with a 2xx status instead of treating it as an empty listing.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(in crate::scaleway) struct SshKeyPage {
    /// Keys on this page.
    pub(in crate::scaleway) ssh_keys: Vec<ProjectSshKey>,
    /// Total number of keys matching the filter across every page.
    pub(in crate::scaleway) total_count: u64,
}

/// Wire shape used to distinguish an omitted default from a non-listing body.
#[derive(Deserialize)]
struct WireSshKeyPage {
    /// Present only when the response includes the `ssh_keys` field.
    #[serde(default)]
    ssh_keys: Option<Vec<ProjectSshKey>>,
    /// Present only when the response includes the `total_count` field.
    #[serde(default)]
    total_count: Option<u64>,
}

impl<'de> Deserialize<'de> for SshKeyPage {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let wire = WireSshKeyPage::deserialize(deserializer)?;
        if wire.ssh_keys.is_none() && wire.total_count.is_none() {
            return Err(serde::de::Error::custom(concat!(
                "response is not an SSH-key listing: neither `ssh_keys` nor ",
                "`total_count` is present"
            )));
        }
        Ok(Self {
            ssh_keys: wire.ssh_keys.unwrap_or_default(),
            total_count: wire.total_count.unwrap_or_default(),
        })
    }
}

/// Why one page of the listing could not be read.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(in crate::scaleway) enum SshKeyListError {
    /// The provider refused the listing (401/403 or `permissions_denied`).
    Forbidden {
        /// HTTP status the provider returned.
        status: u16,
        /// Provider message, truncated to [`MAX_MESSAGE_CHARS`].
        message: String,
    },
    /// A transport, server or unexpected-status failure.
    Unavailable {
        /// Human-readable description, truncated to [`MAX_MESSAGE_CHARS`].
        message: String,
    },
    /// The response body did not decode as the listing model.
    Decode {
        /// Decoder failure description.
        message: String,
    },
}

impl SshKeyListError {
    /// Returns the domain cause the gate acts on.
    ///
    /// The remediation for a forbidden listing belongs to the presentation
    /// layer, so the adapter reports only the cause and the provider detail.
    pub(in crate::scaleway) const fn cause(&self) -> ProjectKeyUnknownCause {
        match self {
            Self::Forbidden { .. } => ProjectKeyUnknownCause::Forbidden,
            Self::Unavailable { .. } => ProjectKeyUnknownCause::Unavailable,
            Self::Decode { .. } => ProjectKeyUnknownCause::Undecodable,
        }
    }

    /// Returns the provider detail for [`crate::backend::ProjectKeyStatus::Unknown`].
    pub(in crate::scaleway) fn detail(&self) -> String {
        match self {
            Self::Forbidden { status, message } => {
                format!("the API key cannot list project SSH keys (HTTP {status}: {message})")
            }
            Self::Unavailable { message } => {
                format!("the project SSH key listing could not be read: {message}")
            }
            Self::Decode { message } => {
                format!("the project SSH key listing could not be decoded: {message}")
            }
        }
    }
}

impl ScalewayBackend {
    /// Fetches one page of the project's SSH keys through the IAM API.
    ///
    /// `project_id` is the backend's configured default project; `page` is
    /// one-based. The query always sends `disabled=false`, and the response is
    /// filtered again by the caller because the provider may still return
    /// disabled entries.
    ///
    /// # Errors
    ///
    /// Returns [`SshKeyListError::Forbidden`] for 401, 403, or a response body
    /// naming `permissions_denied`; [`SshKeyListError::Unavailable`] for a
    /// transport failure or any other non-2xx status; and
    /// [`SshKeyListError::Decode`] when the 2xx body is not the expected
    /// listing model.
    pub(in crate::scaleway) async fn list_project_ssh_keys(
        &self,
        project_id: &str,
        page: u32,
    ) -> Result<SshKeyPage, SshKeyListError> {
        let url = join_url(&self.iam_api_base, SSH_KEYS_PATH);
        let response = checked_response(self.request(Method::GET, &url).query(&[
            ("project_id", project_id),
            ("disabled", "false"),
            ("page", &page.to_string()),
            ("page_size", &PAGE_SIZE.to_string()),
        ]))
        .await
        .map_err(classify_response_error)?;

        let bytes = read_body(response)
            .await
            .map_err(|failure| SshKeyListError::Unavailable {
                message: truncate(&failure.into_provider().to_string()),
            })?;
        decode_json::<SshKeyPage>(&bytes).map_err(|err| SshKeyListError::Decode {
            message: truncate(&err.to_string()),
        })
    }
}

/// Maps a transport or non-2xx response to the listing error vocabulary.
fn classify_response_error(error: ResponseError) -> SshKeyListError {
    match error {
        ResponseError::Transport(detail) => SshKeyListError::Unavailable {
            message: truncate(&format!("Request: {detail}")),
        },
        ResponseError::Status(failure) => classify_failure(&failure),
    }
}

/// Classifies a non-2xx provider failure as forbidden or unavailable.
fn classify_failure(failure: &ProviderFailure) -> SshKeyListError {
    let message = failure_message(failure);
    let is_forbidden = matches!(failure.status, 401 | 403)
        || failure
            .readable_body()
            .is_some_and(|body| body.contains("permissions_denied"));
    if is_forbidden {
        SshKeyListError::Forbidden {
            status: failure.status,
            message,
        }
    } else {
        SshKeyListError::Unavailable {
            message: format!("HTTP {}: {message}", failure.status),
        }
    }
}

/// Extracts a provider message from a captured non-2xx failure.
fn failure_message(failure: &ProviderFailure) -> String {
    failure
        .readable_body()
        .map_or_else(|| failure.body_message(), provider_message)
}

/// Extracts the provider's error message from a response body.
///
/// The IAM API answers errors with `{"type":"...","message":"..."}`. A body
/// that is not that shape is kept as text, so a proxy's HTML error page is
/// still visible to the operator.
fn provider_message(body: &str) -> String {
    let trimmed = body.trim();
    if trimmed.is_empty() {
        return String::from("the provider returned an empty response body");
    }
    match serde_json::from_str::<ProviderError>(trimmed) {
        Ok(error) if !error.message.trim().is_empty() => {
            truncate(&format!("{}: {}", error.etype.trim(), error.message.trim()))
        }
        _ => truncate(trimmed),
    }
}

/// The error envelope the Scaleway APIs return for rejected requests.
#[derive(Deserialize)]
struct ProviderError {
    /// Provider error type, such as `permissions_denied`.
    #[serde(rename = "type", default)]
    etype: String,
    /// Human-readable provider message.
    #[serde(default)]
    message: String,
}

/// Truncates `text` to [`MAX_MESSAGE_CHARS`] characters, appending an ellipsis
/// when it was cut.
fn truncate(text: &str) -> String {
    if text.chars().count() <= MAX_MESSAGE_CHARS {
        return text.to_owned();
    }
    let mut shortened: String = text.chars().take(MAX_MESSAGE_CHARS).collect();
    shortened.push('…');
    shortened
}

#[cfg(test)]
mod tests {
    //! Unit tests for response classification and message extraction.

    use super::*;
    use crate::scaleway::lifecycle::http::FailureBody;

    /// Classifies a status and body the way `classify_failure` does, without
    /// needing a live HTTP response.
    fn classify_status_for_test(status: u16, body: &str) -> SshKeyListError {
        let failure = ProviderFailure {
            status,
            body: FailureBody::Readable(body.to_owned()),
        };
        classify_failure(&failure)
    }

    /// A provider error envelope keeps its type and message.
    #[test]
    fn provider_message_extracts_type_and_message() {
        let body = r#"{"type":"permissions_denied","message":"insufficient permissions"}"#;

        assert_eq!(
            provider_message(body),
            "permissions_denied: insufficient permissions"
        );
    }

    /// A non-JSON body is kept as text.
    #[test]
    fn provider_message_keeps_non_json_text() {
        assert_eq!(
            provider_message("<html>bad gateway</html>"),
            "<html>bad gateway</html>"
        );
    }

    /// An empty body yields a phrase rather than an empty string.
    #[test]
    fn provider_message_describes_an_empty_body() {
        assert_eq!(
            provider_message("  \n "),
            "the provider returned an empty response body"
        );
    }

    /// A forbidden error is classified as forbidden and reports the provider
    /// detail and domain cause without embedding the permission remedy.
    #[test]
    fn forbidden_errors_report_cause_and_provider_detail() {
        let error = SshKeyListError::Forbidden {
            status: 403,
            message: String::from("permissions_denied: denied"),
        };

        assert_eq!(error.cause(), ProjectKeyUnknownCause::Forbidden);
        let detail = error.detail();
        assert!(detail.contains("HTTP 403"), "{detail}");
        assert!(detail.contains("permissions_denied"), "{detail}");
        assert!(!detail.contains("SSHKeysReadOnly"), "{detail}");
    }

    /// A 401 with a `permissions_denied` body is forbidden, not unavailable.
    #[test]
    fn a_401_with_permissions_denied_is_forbidden() {
        let error =
            classify_status_for_test(401, r#"{"type":"permissions_denied","message":"no"}"#);
        assert!(matches!(
            error,
            SshKeyListError::Forbidden { status: 401, .. }
        ));
    }

    /// A 500 is unavailable, not forbidden.
    #[test]
    fn a_500_is_unavailable() {
        let error = classify_status_for_test(500, "internal error");
        assert!(matches!(error, SshKeyListError::Unavailable { .. }));
    }

    /// An unreadable non-2xx body keeps the body-read detail and status.
    #[test]
    fn an_unreadable_body_is_unavailable_with_its_detail() {
        let failure = ProviderFailure {
            status: 500,
            body: FailureBody::Unreadable(String::from("connection reset")),
        };
        let error = classify_failure(&failure);

        let SshKeyListError::Unavailable { message } = error else {
            panic!("an unreadable 500 must be unavailable");
        };
        assert!(message.contains("HTTP 500"), "{message}");
        assert!(message.contains("connection reset"), "{message}");
    }

    /// A long message is truncated with an ellipsis.
    #[test]
    fn truncate_limits_long_text() {
        let long = "x".repeat(MAX_MESSAGE_CHARS + 10);
        let shortened = truncate(&long);

        assert_eq!(shortened.chars().count(), MAX_MESSAGE_CHARS + 1);
        assert!(shortened.ends_with('…'));
    }
}
