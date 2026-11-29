//! Unit tests for boot-volume configuration and its validation.
//!
//! These live in their own test binary so the shared configuration fixtures
//! stay in `config_tests` and each file stays small. The settings are decimal
//! gigabytes and are kept separate from the cache volume, which is what the
//! cases below pin.

#[path = "common/test_constants.rs"]
mod test_constants;

use mockable::MockEnv;
use mriya::{BootVolumeType, ScalewayConfig};
use ortho_config::OrthoConfig;
use rstest::*;
use test_constants::DEFAULT_INSTANCE_TYPE;

/// An environment whose `HOME` is unset, so `as_request_with_env` reads no
/// process environment.
fn unset_home() -> MockEnv {
    let mut env = MockEnv::new();
    env.expect_raw()
        .returning(|_| Err(std::env::VarError::NotPresent));
    env.expect_string().returning(|_| None);
    env
}

/// A configuration with every required field present.
#[fixture]
fn valid_config() -> ScalewayConfig {
    ScalewayConfig {
        access_key: Some(String::from("SCWACCESSKEYEXAMPLE")),
        secret_key: String::from("SCWSECRETKEYEXAMPLE"),
        default_organization_id: None,
        default_project_id: String::from("11111111-2222-3333-4444-555555555555"),
        default_zone: String::from("fr-par-1"),
        default_instance_type: String::from(DEFAULT_INSTANCE_TYPE),
        default_image: String::from("ubuntu-22-04"),
        default_architecture: String::from("x86_64"),
        default_volume_id: None,
        boot_volume_type: None,
        boot_volume_size_gb: None,
        cloud_init_user_data: None,
        cloud_init_user_data_file: None,
    }
}

/// One boot-setting case: what the profile says and what the request should
/// carry.
#[derive(Clone, Copy, Debug)]
struct BootSettingCase {
    /// Configured `boot_volume_type`.
    configured_type: Option<&'static str>,
    /// Configured `boot_volume_size_gb`.
    configured_size: Option<u32>,
    /// Type the request should carry.
    expected_type: Option<BootVolumeType>,
    /// Size the request should carry.
    expected_size: Option<u32>,
}

/// Boot-volume settings reach the request unchanged, keeping the cache volume
/// separate.
///
/// The cache volume ID and the boot-storage settings travel on different
/// fields: a request that sets both must show both, and a request that sets
/// only one must leave the other at its default.
#[rstest]
#[case::both_explicit(BootSettingCase {
    configured_type: Some("l_ssd"),
    configured_size: Some(20),
    expected_type: Some(BootVolumeType::Local),
    expected_size: Some(20),
})]
#[case::type_only(BootSettingCase {
    configured_type: Some("sbs_volume"),
    configured_size: None,
    expected_type: Some(BootVolumeType::Sbs),
    expected_size: None,
})]
#[case::size_only(BootSettingCase {
    configured_type: None,
    configured_size: Some(30),
    expected_type: None,
    expected_size: Some(30),
})]
#[case::neither(BootSettingCase {
    configured_type: None,
    configured_size: None,
    expected_type: None,
    expected_size: None,
})]
fn boot_volume_settings_reach_the_request(
    valid_config: ScalewayConfig,
    #[case] case: BootSettingCase,
) {
    let cfg = ScalewayConfig {
        default_volume_id: Some(String::from("vol-cache")),
        boot_volume_type: case.configured_type.map(str::to_owned),
        boot_volume_size_gb: case.configured_size,
        ..valid_config
    };

    let request = cfg
        .as_request_with_env(&unset_home())
        .expect("boot-volume settings should produce a request");

    assert_eq!(request.boot_volume.volume_type, case.expected_type);
    assert_eq!(request.boot_volume.size_gb, case.expected_size);
    assert_eq!(
        request.volume_id.as_deref(),
        Some("vol-cache"),
        "the cache volume must be unaffected by the boot settings"
    );
}

/// A boot-volume setting the provider cannot accept, used to select a case.
#[derive(Clone, Copy, Debug)]
enum InvalidSetting {
    /// The deprecated `b_ssd` storage type.
    UnsupportedType,
    /// A zero capacity.
    ZeroSize,
}

/// The names a refusal must carry.
#[derive(Clone, Copy, Debug)]
struct ExpectedRoutes {
    /// Value fragment expected in the message; empty to skip.
    value: &'static str,
    /// Environment variable expected.
    env_var: &'static str,
    /// TOML key expected.
    toml_key: &'static str,
}

/// A value the provider cannot accept is refused, naming the environment
/// variable and the TOML key to change.
#[rstest]
#[case::unsupported_type(
    InvalidSetting::UnsupportedType,
    ExpectedRoutes {
        value: "b_ssd",
        env_var: "SCW_BOOT_VOLUME_TYPE",
        toml_key: "boot_volume_type",
    }
)]
#[case::zero_size(
    InvalidSetting::ZeroSize,
    ExpectedRoutes {
        value: "",
        env_var: "SCW_BOOT_VOLUME_SIZE_GB",
        toml_key: "boot_volume_size_gb",
    }
)]
fn invalid_boot_volume_settings_name_both_routes(
    valid_config: ScalewayConfig,
    #[case] setting: InvalidSetting,
    #[case] routes: ExpectedRoutes,
) {
    let cfg = match setting {
        InvalidSetting::UnsupportedType => ScalewayConfig {
            boot_volume_type: Some(String::from(routes.value)),
            ..valid_config
        },
        InvalidSetting::ZeroSize => ScalewayConfig {
            boot_volume_size_gb: Some(0),
            ..valid_config
        },
    };

    let error = cfg
        .resolve_boot_volume()
        .expect_err("an invalid setting must be refused");
    let message = error.to_string();
    if !routes.value.is_empty() {
        assert!(message.contains(routes.value), "{message}");
    }
    assert!(message.contains(routes.env_var), "{message}");
    assert!(message.contains(routes.toml_key), "{message}");
}

/// A blank boot-volume type is treated as unset rather than refused, so an
/// empty environment variable cannot break a run.
#[rstest]
#[case::blank("   ")]
#[case::empty("")]
fn blank_boot_volume_type_is_unset(valid_config: ScalewayConfig, #[case] value: &str) {
    let cfg = ScalewayConfig {
        boot_volume_type: Some(value.to_owned()),
        ..valid_config
    };

    let resolved = cfg
        .resolve_boot_volume()
        .expect("a blank type should be treated as unset");
    assert_eq!(resolved.volume_type, None);
}

/// The real loader maps both boot settings from the environment.
///
/// The other cases construct `ScalewayConfig` directly; this one exercises the
/// `ortho_config` loader and its `SCW` prefix, which is the route the user
/// guide documents while issue #195 keeps the file keys unread. The injected
/// `MapEnv` keeps the load hermetic, so no process environment is mutated.
#[test]
fn the_loader_reads_both_boot_settings_from_the_environment() {
    let env = std::sync::Arc::new(
        ortho_config::MapEnv::new()
            .with_current_dir("/nonexistent/mriya-loader-test")
            .with_var("SCW_SECRET_KEY", "SCWSECRETKEYEXAMPLE")
            .with_var(
                "SCW_DEFAULT_PROJECT_ID",
                "11111111-2222-3333-4444-555555555555",
            )
            .with_var("SCW_BOOT_VOLUME_TYPE", "sbs_volume")
            .with_var("SCW_BOOT_VOLUME_SIZE_GB", "25"),
    );
    let config = ScalewayConfig::load_from_iter_with_env(["mriya"], env)
        .expect("the injected environment should load");

    assert_eq!(config.boot_volume_type.as_deref(), Some("sbs_volume"));
    assert_eq!(config.boot_volume_size_gb, Some(25));
}
