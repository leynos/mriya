//! Tests for the Scaleway backend builder and accessors.

use std::time::{Duration, UNIX_EPOCH};

use super::{RunIdentity, ScalewayBackend};
use crate::{config::ScalewayConfig, run_control::RunControl};

/// Builds a minimal valid backend for builder tests.
fn backend() -> ScalewayBackend {
    ScalewayBackend::new(ScalewayConfig {
        access_key: None,
        secret_key: String::from("secret"),
        default_organization_id: None,
        default_project_id: String::from("proj"),
        default_zone: String::from("zone"),
        default_instance_type: String::from("DEV1-S"),
        default_image: String::from("Ubuntu 24.04 Noble Numbat"),
        default_architecture: String::from("x86_64"),
        default_volume_id: None,
        boot_volume_type: None,
        boot_volume_size_gb: None,
        cloud_init_user_data: None,
        cloud_init_user_data_file: None,
    })
    .expect("the test configuration is valid")
}

#[test]
fn builders_install_identity_control_client_and_bases() {
    let identity = RunIdentity::generate(UNIX_EPOCH + Duration::from_secs(100))
        .expect("the identity is representable");
    let control = RunControl::new();
    let backend = backend()
        .with_run_identity(identity.clone())
        .with_run_control(control.clone())
        .with_http_client(reqwest::Client::new())
        .with_api_bases("http://127.0.0.1:1/instance", "http://127.0.0.1:1/block");

    assert_eq!(backend.run_identity(), Some(&identity));
    assert!(backend.run_control().is_some());
    assert_eq!(backend.instance_api_base, "http://127.0.0.1:1/instance");
    assert_eq!(backend.block_api_base, "http://127.0.0.1:1/block");
    // `RunControl` clones share one inner state, so a stop recorded on the
    // caller's handle is visible through the installed one and vice versa.
    let _recorded = control.request_stop(crate::run_control::StopReason::Interrupted);
    assert_eq!(
        backend
            .run_control()
            .and_then(crate::run_control::RunControl::stop_reason),
        Some(crate::run_control::StopReason::Interrupted)
    );
}

#[test]
fn a_default_backend_has_no_identity_or_control() {
    let backend = backend();
    assert!(backend.run_identity().is_none());
    assert!(backend.run_control().is_none());
}
