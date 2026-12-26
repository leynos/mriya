//! Tolerant local model of the Scaleway API error payload.
//!
//! The provider sends error bodies whose optional fields vary by endpoint and
//! version. Unknown fields are ignored and every modelled field is optional so
//! a response that only carries a message still yields a useful failure.

use serde::Deserialize;

use crate::backend::InstanceRequest;

/// The subset of a Scaleway API error body the lifecycle inspects.
///
/// # Examples
///
/// ```ignore
/// let error: ApiErrorBody = serde_json::from_str(
///     r#"{"type":"invalid_arguments","message":"no stock","resource":"commercial_type"}"#,
/// )?;
/// assert_eq!(error.error_type.as_deref(), Some("invalid_arguments"));
/// assert_eq!(error.resource.as_deref(), Some("commercial_type"));
/// ```
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq)]
pub(super) struct ApiErrorBody {
    /// Provider error category, serialized as `type`.
    #[serde(rename = "type", default)]
    pub(super) error_type: Option<String>,
    /// Human-readable provider message.
    #[serde(default)]
    pub(super) message: Option<String>,
    /// Resource the provider blamed, when it named one.
    #[serde(default)]
    pub(super) resource: Option<String>,
    /// Identifier of the blamed resource, when the provider supplied one.
    #[serde(default)]
    pub(super) resource_id: Option<String>,
}

impl ApiErrorBody {
    /// Decodes a provider error body, ignoring unknown fields.
    ///
    /// For example, a body with extra metadata decodes while a non-JSON body
    /// yields `None`.
    pub(super) fn parse(bytes: &[u8]) -> Option<Self> { serde_json::from_slice(bytes).ok() }

    /// Returns the provider category and message when both are present.
    ///
    /// A body with only a message is not treated as structured, because the
    /// common rendering preserves the full raw body instead of inventing an
    /// empty category.
    pub(super) fn structured(&self) -> Option<(&str, &str)> {
        self.error_type.as_deref().zip(self.message.as_deref())
    }

    /// Reports whether this error identifies the requested instance type.
    ///
    /// For example, a `resource` of `commercial_type` matches, and so does a
    /// `resource_id` equal to the requested commercial type.
    pub(super) fn identifies_instance_type(&self, request: &InstanceRequest) -> bool {
        self.resource.as_deref() == Some("commercial_type")
            || self
                .resource_id
                .as_deref()
                .is_some_and(|id| id == request.instance_type)
    }
}

#[cfg(test)]
mod tests {
    //! Unit tests for tolerant error-body decoding.

    use rstest::rstest;

    use super::ApiErrorBody;
    use crate::backend::InstanceRequest;

    /// A request naming the commercial type used by classification cases.
    fn request() -> InstanceRequest {
        InstanceRequest::builder()
            .image_label("image")
            .instance_type("DEV1-S")
            .zone("zone")
            .project_id("proj")
            .architecture("x86_64")
            .build()
            .expect("a complete request should build")
    }

    /// Unknown fields and missing optional fields are tolerated.
    #[test]
    fn tolerates_unknown_and_missing_fields() {
        let body = ApiErrorBody::parse(
            br#"{"type":"denied","message":"no access","future":{"nested":true}}"#,
        )
        .expect("a valid error body should decode");
        assert_eq!(body.structured(), Some(("denied", "no access")));
        assert_eq!(body.resource, None);
    }

    /// A body with only a message is readable but not structured.
    #[test]
    fn message_only_body_is_not_structured() {
        let body = ApiErrorBody::parse(br#"{"message":"invalid user data"}"#)
            .expect("a message-only body should decode");
        assert_eq!(body.structured(), None);
    }

    /// The instance-type predicate accepts either identifying field.
    #[rstest]
    #[case::resource(Some("commercial_type"), None, true)]
    #[case::resource_id(Some("server"), Some("DEV1-S"), true)]
    #[case::other_id(Some("server"), Some("GP1-XS"), false)]
    #[case::unrelated(None, None, false)]
    fn identifies_the_requested_instance_type(
        #[case] resource: Option<&str>,
        #[case] resource_id: Option<&str>,
        #[case] expected: bool,
    ) {
        let body = ApiErrorBody {
            error_type: Some(String::from("invalid_arguments")),
            message: Some(String::from("boom")),
            resource: resource.map(str::to_owned),
            resource_id: resource_id.map(str::to_owned),
        };
        assert_eq!(
            body.identifies_instance_type(&request()),
            expected,
            "unexpected classification for {body:?}"
        );
    }
}
