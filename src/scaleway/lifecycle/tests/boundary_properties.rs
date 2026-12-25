//! Generated properties for the boundary's error and cleanup rules.
//!
//! These complement the named `rstest` tables: they sample arbitrary non-2xx
//! statuses and readable bodies to check that rendering keeps the status and
//! body, and that attachment cleanup follows the numeric status alone.

use proptest::prelude::*;

use super::{
    super::http::{FailureBody, ProviderFailure, ResponseError},
    base_request,
};
use crate::{
    backend::InstanceHandle,
    scaleway::{ScalewayBackend, ScalewayBackendError},
};

/// A body that is readable text but never a structured API error.
fn plain_body() -> impl Strategy<Value = String> { "[a-z ]{1,24}" }

/// An instance handle used by the cleanup property.
fn cleanup_handle() -> InstanceHandle {
    InstanceHandle {
        id: String::from("srv-1"),
        zone: String::from("zone"),
        boot_volume: None,
    }
}

proptest! {
    /// A readable non-2xx create body renders as `Rejected` with its status and
    /// body preserved for any status outside the 2xx range.
    #[test]
    fn create_rejection_keeps_generated_status_and_body(
        status in 300_u16..=599,
        body in plain_body(),
    ) {
        let request = base_request();
        let error = ScalewayBackend::create_response_error(
            &request,
            ResponseError::Status(ProviderFailure {
                status,
                body: FailureBody::Readable(body.clone()),
            }),
        );
        prop_assert_eq!(
            error,
            ScalewayBackendError::Rejected {
                message: format!("status {status}: {body}"),
            }
        );
    }

    /// A readable non-2xx provider failure keeps its status and body when
    /// rendered through the generic provider mapping.
    #[test]
    fn provider_failure_rendering_keeps_generated_status_and_body(
        status in 300_u16..=599,
        body in plain_body(),
    ) {
        let failure = ProviderFailure {
            status,
            body: FailureBody::Readable(body.clone()),
        };
        prop_assert_eq!(failure.render(), format!("status {status}: {body}"));
        prop_assert_eq!(
            failure.into_provider(),
            ScalewayBackendError::Provider {
                message: format!("status {status}: {body}"),
            }
        );
    }

    /// Attachment cleanup follows the numeric status alone: only 400–499
    /// permits deleting the server, for every generated HTTP status.
    #[test]
    fn cleanup_follows_the_numeric_status_only(status in 100_u16..=599) {
        let failure = ScalewayBackend::classify_attachment_failure(
            &cleanup_handle(),
            "vol-cache",
            ScalewayBackendError::VolumeAttachmentFailed {
                volume_id: String::from("vol-cache"),
                instance_id: String::from("srv-1"),
                status,
                message: String::from("response body unreadable: truncated"),
            },
        );
        prop_assert_eq!(failure.keep_server, !(400..500).contains(&status));
    }
}
