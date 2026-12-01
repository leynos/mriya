//! Tests for backend classification and rollback action selection.

use rstest::rstest;

use super::{ScalewayBackend, ScalewayBackendError, may_have_created};

/// Each action set and the shutdown action the rollback should choose.
#[rstest]
#[case::power_off(vec![String::from("poweroff")], Some("poweroff"))]
#[case::graceful_stop(vec![String::from("stop")], Some("stop"))]
#[case::power_off_first(
    vec![String::from("stop"), String::from("poweroff")],
    Some("poweroff")
)]
#[case::no_stop_action(vec![String::from("reboot")], None)]
fn stop_action_selects_a_supported_shutdown(
    #[case] allowed: Vec<String>,
    #[case] expected: Option<&str>,
) {
    assert_eq!(
        ScalewayBackend::stop_action(&allowed),
        expected,
        "unexpected stop action for {allowed:?}"
    );
}

#[test]
fn only_an_uncertain_provider_failure_may_have_created_a_resource() {
    assert!(may_have_created(&ScalewayBackendError::Provider {
        message: String::from("connection reset"),
    }));
}

#[test]
fn a_validation_rejection_cannot_have_created_a_resource() {
    assert!(!may_have_created(&ScalewayBackendError::Validation(
        String::from("zone")
    )));
    assert!(!may_have_created(&ScalewayBackendError::Rejected {
        message: String::from("no such image"),
    }));
    assert!(!may_have_created(
        &ScalewayBackendError::InstanceTypeUnavailable {
            instance_type: String::from("DEV1-XL"),
            zone: String::from("fr-par-1"),
        }
    ));
}

#[test]
fn a_definite_rejection_says_the_provider_refused() {
    let error = ScalewayBackendError::Rejected {
        message: String::from("no such image"),
    };
    assert!(error.to_string().contains("rejected"), "{error}");
}

#[test]
fn user_data_rollback_display_keeps_both_outcomes() {
    let error = ScalewayBackendError::UserDataRollbackFailed {
        primary: Box::new(ScalewayBackendError::UserDataFailed {
            instance_id: String::from("srv-1"),
            message: String::from("invalid user data"),
        }),
        cleanup: Box::new(ScalewayBackendError::PowerOffNotAllowed {
            instance_id: String::from("srv-1"),
            state: String::from("running"),
        }),
    };
    assert_eq!(
        error.to_string(),
        "failed to set cloud-init user-data on instance srv-1: invalid user data \
         (cleanup also failed: instance srv-1 in state running offers no action to \
         stop it)"
    );
}
