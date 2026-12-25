//! HTTP boundary for the Scaleway IAM SSH-key listing.
//!
//! The pre-allocation `project-key` gate needs to know whether the project has
//! at least one enabled SSH key. The IAM API is the only documented source for
//! that fact, and it is a separate service from the Instances API, so it has
//! its own injectable base URL. The listing deliberately decodes only the
//! `disabled` flag and the `total_count`; the public key material is ignored by
//! serde, so it cannot reach an error message, a log line, or a `Debug`
//! rendering.

use reqwest::Response;
use serde::Deserialize;

use super::{HTTP_CLIENT, HTTP_TIMEOUT};
use crate::scaleway::ScalewayBackend;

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
#[derive(Clone, Debug, Deserialize, Eq, PartialEq)]
pub(in crate::scaleway) struct SshKeyPage {
    /// Keys on this page.
    #[serde(default)]
    pub(in crate::scaleway) ssh_keys: Vec<ProjectSshKey>,
    /// Total number of keys matching the filter across every page.
    #[serde(default)]
    pub(in crate::scaleway) total_count: u64,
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
    /// Returns a concise reason suitable for a [`crate::backend::ProjectKeyStatus::Unknown`].
    pub(in crate::scaleway) fn reason(&self) -> String {
        match self {
            Self::Forbidden { status, message } => format!(
                "the API key cannot list project SSH keys (HTTP {status}: {message}); grant the \
                 SSHKeysReadOnly permission set"
            ),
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
        let url = format!("{}{SSH_KEYS_PATH}", self.iam_api_base);
        let response = HTTP_CLIENT
            .get(&url)
            .header("X-Auth-Token", &self.config.secret_key)
            .query(&[
                ("project_id", project_id),
                ("disabled", "false"),
                ("page", &page.to_string()),
                ("page_size", &PAGE_SIZE.to_string()),
            ])
            .timeout(HTTP_TIMEOUT)
            .send()
            .await
            .map_err(|err| SshKeyListError::Unavailable {
                message: truncate(&err.to_string()),
            })?;

        let status = response.status();
        if !status.is_success() {
            return Err(classify_http_failure(status.as_u16(), response).await);
        }

        response
            .json::<SshKeyPage>()
            .await
            .map_err(|err| SshKeyListError::Decode {
                message: truncate(&err.to_string()),
            })
    }
}

/// Classifies a non-2xx response as forbidden or unavailable.
async fn classify_http_failure(status: u16, response: Response) -> SshKeyListError {
    let body = response.text().await.unwrap_or_default();
    let message = provider_message(&body);
    classify_status(status, &body, message)
}

/// Returns whether `status` or the response body signals a permission refusal.
fn is_forbidden_response(status: u16, body: &str) -> bool {
    matches!(status, 401 | 403) || body.contains("permissions_denied")
}

/// Maps a status and body to the matching listing error.
fn classify_status(status: u16, body: &str, message: String) -> SshKeyListError {
    if is_forbidden_response(status, body) {
        SshKeyListError::Forbidden { status, message }
    } else {
        SshKeyListError::Unavailable {
            message: format!("HTTP {status}: {message}"),
        }
    }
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

    /// Classifies a status and body the way `classify_http_failure` does,
    /// without needing a live HTTP response.
    fn classify_status_for_test(status: u16, body: &str) -> SshKeyListError {
        classify_status(status, body, provider_message(body))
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

    /// A forbidden error is classified as forbidden and mentions the
    /// permission set in its reason.
    #[test]
    fn forbidden_errors_name_the_permission_set() {
        let error = SshKeyListError::Forbidden {
            status: 403,
            message: String::from("permissions_denied: denied"),
        };

        let reason = error.reason();
        assert!(reason.contains("HTTP 403"), "{reason}");
        assert!(reason.contains("permissions_denied"), "{reason}");
        assert!(reason.contains("SSHKeysReadOnly"), "{reason}");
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

    /// A long message is truncated with an ellipsis.
    #[test]
    fn truncate_limits_long_text() {
        let long = "x".repeat(MAX_MESSAGE_CHARS + 10);
        let shortened = truncate(&long);

        assert_eq!(shortened.chars().count(), MAX_MESSAGE_CHARS + 1);
        assert!(shortened.ends_with('…'));
    }
}
