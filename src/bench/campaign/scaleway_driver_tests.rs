//! Tests for the driver's record-building half that need no provider.

use super::*;

/// Returns a driver built from fixed configuration.
fn test_driver() -> ScalewayDriver {
    ScalewayDriver {
        config: ScalewayConfig {
            access_key: None,
            secret_key: String::from("dummy"),
            default_organization_id: None,
            default_project_id: String::from("proj"),
            default_zone: String::from("fr-par-1"),
            default_instance_type: String::from("DEV1-S"),
            default_image: String::from("ubuntu"),
            default_architecture: String::from("x86_64"),
            default_volume_id: None,
            boot_volume_type: None,
            boot_volume_size_gb: None,
            cloud_init_user_data: None,
            cloud_init_user_data_file: None,
        },
        sync_config: SyncConfig {
            rsync_bin: String::from("rsync"),
            ssh_bin: String::from("ssh"),
            ssh_user: String::from("root"),
            remote_path: String::from("/home/ubuntu/project"),
            ssh_batch_mode: true,
            ssh_strict_host_key_checking: false,
            ssh_known_hosts_file: String::from("/dev/null"),
            ssh_identity_file: None,
            volume_mount_path: String::from("/mriya"),
            route_build_caches: true,
            create_cache_directories: true,
            ssh_access: crate::sync::SshAccessSetting::ProjectKey,
            ssh_identities_only: false,
        },
        scw_bin: String::from("scw"),
    }
}

/// Returns a planned attempt for the driver's request-building tests.
fn test_attempt() -> PlannedAttempt {
    PlannedAttempt {
        workload_id: String::from("cold-build"),
        repetition: 1,
        role: crate::bench::record::RunRole::Timed,
        provider: String::from("scaleway"),
        product: String::from("DEV1-S"),
        planned_lifetime_nanos: 60_000_000_000,
        estimated_micros: 1,
    }
}

#[test]
fn the_driver_serves_scaleway() {
    assert_eq!(test_driver().provider(), "scaleway");
}

#[test]
fn a_request_uses_the_attempt_product_and_the_configured_zone() {
    let driver = test_driver();
    let request = driver
        .request("campaign", &test_attempt())
        .expect("the request builds");
    assert_eq!(request.instance_type, "DEV1-S");
    assert_eq!(request.zone, "fr-par-1");
    assert_eq!(request.project_id, "proj");
}

#[test]
fn the_debug_output_names_the_zone_and_product() {
    let text = format!("{:?}", test_driver());
    assert!(text.contains("fr-par-1"), "{text}");
    assert!(text.contains("DEV1-S"), "{text}");
}

#[test]
fn ephemeral_access_is_rejected_for_campaigns() {
    let mut driver = test_driver();
    driver.sync_config.ssh_access = crate::sync::SshAccessSetting::Ephemeral;
    driver.sync_config.ssh_identity_file = None;
    let error = driver
        .ensure_supported_access()
        .expect_err("ephemeral mode must be refused");
    assert!(
        error.contains("not supported for benchmark campaigns"),
        "{error}"
    );
}

#[test]
fn project_key_and_external_access_are_accepted_for_campaigns() {
    for mode in [
        crate::sync::SshAccessSetting::ProjectKey,
        crate::sync::SshAccessSetting::External,
    ] {
        let mut driver = test_driver();
        driver.sync_config.ssh_access = mode;
        driver
            .ensure_supported_access()
            .expect("supported access mode must pass");
    }
}
