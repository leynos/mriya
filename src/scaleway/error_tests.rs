//! Provider error mapping tests.

use super::{BackendError, ScalewayBackendError};

#[test]
fn an_invalid_request_value_maps_to_a_validation_error() {
    let mapped = ScalewayBackendError::from(BackendError::InvalidValue(String::from(
        "expires_at_unix_seconds",
    )));

    assert_eq!(
        mapped,
        ScalewayBackendError::Validation(String::from("expires_at_unix_seconds"))
    );
}
