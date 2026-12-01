//! Unit-level tests for Scaleway backend helper error variants.

use mriya::{ScalewayBackendError, UnreadableCreateResponseDetails};

#[test]
fn missing_public_ip_error_variant_available() {
    let error = ScalewayBackendError::MissingPublicIp {
        instance_id: String::from("instance-id"),
    };
    assert_eq!(
        error.to_string(),
        "instance instance-id missing public IPv4 address"
    );
}

#[test]
fn power_on_not_allowed_error_variant_available() {
    let error = ScalewayBackendError::PowerOnNotAllowed {
        instance_id: String::from("instance-id"),
        state: String::from("stopped"),
    };
    assert_eq!(
        error.to_string(),
        "instance instance-id in state stopped cannot be powered on"
    );
}

/// The dedicated variant names the resource, and the teardown outcome only
/// appears when the best-effort delete did not confirm the server gone.
#[test]
fn unreadable_create_response_error_reports_the_allocation() {
    let details = |teardown_failure| {
        Box::new(UnreadableCreateResponseDetails {
            server_id: String::from("srv-1"),
            zone: String::from("fr-par-1"),
            message: String::from("missing field `name`"),
            teardown_failure,
            source: Box::new(ScalewayBackendError::Provider {
                message: String::from("missing field `name`"),
            }),
        })
    };
    let error = ScalewayBackendError::UnreadableCreateResponse(details(None));
    assert_eq!(
        error.to_string(),
        "created server srv-1 in zone fr-par-1 response could not be read: missing field `name`"
    );

    let with_teardown =
        ScalewayBackendError::UnreadableCreateResponse(details(Some(String::from("denied"))));
    assert!(
        with_teardown
            .to_string()
            .ends_with("(teardown also failed: denied)"),
        "{with_teardown}"
    );
}
