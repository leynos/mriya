//! Sync configuration validation and destination construction tests.

use std::net::Ipv4Addr;

use rstest::rstest;

use super::{
    super::*,
    fixtures::{base_config, networking},
};
use crate::backend::InstanceNetworking;

/// Helper to assert validation rejects empty or whitespace values for a given field.
fn assert_validation_rejects_field<F>(mut cfg: SyncConfig, field_name: &str, set_field: F)
where
    F: Fn(&mut SyncConfig, String),
{
    for invalid in ["", "  "] {
        set_field(&mut cfg, invalid.to_owned());
        let Err(err) = cfg.validate() else {
            panic!("{field_name} '{invalid}' should fail");
        };
        let SyncError::InvalidConfig { ref field } = err else {
            panic!("expected InvalidConfig for {field_name}, got {err:?}");
        };
        assert_eq!(field, field_name, "expected invalid field {field_name}");
    }
}

/// Helper to assert that SSH identity validation fails with the expected error.
///
/// This is an assertion helper rather than an arrangement helper, so it
/// reports a wrong outcome with `panic!` instead of propagating a `Result`:
/// there is no error to hand back, because an `Ok(())` is exactly the
/// failure. It still avoids the four unwrapping methods the policy names.
fn assert_ssh_identity_validation_fails(
    base_config: SyncConfig,
    ssh_identity_file: Option<String>,
) {
    let cfg = SyncConfig {
        ssh_identity_file,
        ..base_config
    };
    let Err(err) = cfg.validate() else {
        panic!("ssh_identity_file validation should fail");
    };
    let SyncError::InvalidConfig { ref field } = err else {
        panic!("expected InvalidConfig, got {err:?}");
    };
    assert_eq!(field, "ssh_identity_file");
}

fn set_rsync_bin(cfg: &mut SyncConfig, val: String) { cfg.rsync_bin = val; }

fn set_ssh_bin(cfg: &mut SyncConfig, val: String) { cfg.ssh_bin = val; }

fn set_ssh_user(cfg: &mut SyncConfig, val: String) { cfg.ssh_user = val; }

fn set_remote_path(cfg: &mut SyncConfig, val: String) { cfg.remote_path = val; }

#[rstest]
fn sync_config_validate_accepts_defaults(base_config: SyncConfig) {
    base_config
        .validate()
        .expect("sync configuration should validate");
}

#[rstest]
fn sync_config_validate_accepts_none_ssh_identity(base_config: SyncConfig) {
    let cfg = SyncConfig {
        ssh_identity_file: None,
        ..base_config
    };
    cfg.validate()
        .expect("None ssh_identity_file should be valid (SSH uses defaults)");
}

/// Loads through injected sources so the assertion does not depend on the
/// process environment or a developer's real configuration files.
#[test]
fn volume_mount_path_uses_default_when_unset() {
    use std::sync::Arc;

    use ortho_config::{MapEnv, OrthoConfig as _, SharedEnvSource, SharedScanEnvSource};

    let tmp = tempfile::TempDir::new().expect("tempdir");
    let home = camino::Utf8PathBuf::from_path_buf(tmp.path().to_path_buf())
        .expect("temp path should be utf8");
    // The working directory is pinned to the temporary home, and the
    // selector is empty, so `ortho_config` 0.12.0 keeps automatic discovery
    // enabled but cannot read a `mriya.toml` in the checkout or anywhere else.
    let environment = Arc::new(
        MapEnv::new()
            .with_current_dir(&home)
            .with_var("HOME", home.as_str())
            .with_var("XDG_CONFIG_HOME", home.as_str())
            .with_var("XDG_CONFIG_DIRS", home.as_str())
            .with_var("MRIYA_CONFIG_PATH", ""),
    );
    let discovery: SharedEnvSource = environment.clone();
    let merge: SharedScanEnvSource = environment;
    let sync_config = SyncConfig::load_from_iter_with_sources(["mriya"], discovery, merge)
        .expect("SyncConfig should load with defaults");

    assert_eq!(
        sync_config.volume_mount_path, DEFAULT_VOLUME_MOUNT_PATH,
        "volume_mount_path should default to DEFAULT_VOLUME_MOUNT_PATH when omitted"
    );
}

#[rstest]
#[case("rsync_bin", set_rsync_bin)]
#[case("ssh_bin", set_ssh_bin)]
#[case("ssh_user", set_ssh_user)]
#[case("remote_path", set_remote_path)]
fn sync_config_validation_rejects_invalid_field(
    base_config: SyncConfig,
    #[case] field_name: &str,
    #[case] set_field: fn(&mut SyncConfig, String),
) {
    assert_validation_rejects_field(base_config, field_name, set_field);
}

#[rstest]
fn sync_config_validation_rejects_empty_ssh_identity(base_config: SyncConfig) {
    assert_ssh_identity_validation_fails(base_config.clone(), Some(String::new()));
    assert_ssh_identity_validation_fails(base_config, Some(String::from("  ")));
}

#[rstest]
fn sync_error_invalid_config_produces_actionable_message(base_config: SyncConfig) {
    let cfg = SyncConfig {
        ssh_identity_file: Some(String::new()),
        ..base_config
    };
    let err = cfg
        .validate()
        .expect_err("empty ssh_identity_file should fail");
    let message = err.to_string();
    assert!(
        message.contains("MRIYA_SYNC_SSH_IDENTITY_FILE"),
        "error should mention env var: {message}"
    );
    assert!(
        message.contains("mriya.toml"),
        "error should mention config file: {message}"
    );
}

#[rstest]
fn remote_destination_builds_expected_values(
    base_config: SyncConfig,
    networking: InstanceNetworking,
) {
    let cfg = SyncConfig {
        ssh_user: String::from("alice"),
        remote_path: String::from("/dst"),
        ..base_config
    };
    let dest = cfg.remote_destination(&networking);
    let SyncDestination::Remote {
        user,
        host,
        port,
        path,
    } = dest
    else {
        panic!("expected remote destination");
    };
    assert_eq!(user, "alice");
    assert_eq!(host, Ipv4Addr::LOCALHOST.to_string());
    assert_eq!(port, 2222);
    assert_eq!(path, Utf8PathBuf::from("/dst"));
}

/// Loads `SyncConfig` from an injected environment, isolated from the
/// process environment and the checkout's own configuration files.
fn load_sync_from_vars(vars: &[(&str, &str)]) -> Result<SyncConfig, String> {
    use std::sync::Arc;

    use ortho_config::{MapEnv, OrthoConfig as _, SharedEnvSource, SharedScanEnvSource};

    let tmp = tempfile::TempDir::new().expect("tempdir");
    let home = camino::Utf8PathBuf::from_path_buf(tmp.path().to_path_buf())
        .expect("temp path should be utf8");
    let mut env = MapEnv::new()
        .with_current_dir(&home)
        .with_var("HOME", home.as_str())
        .with_var("XDG_CONFIG_HOME", home.as_str())
        .with_var("XDG_CONFIG_DIRS", home.as_str())
        .with_var("MRIYA_CONFIG_PATH", "");
    for (key, value) in vars {
        env = env.with_var(*key, *value);
    }
    let shared = Arc::new(env);
    let discovery: SharedEnvSource = shared.clone();
    let merge: SharedScanEnvSource = shared;
    SyncConfig::load_from_iter_with_sources(["mriya"], discovery, merge)
        .map_err(|err| err.to_string())
}

/// Each documented mode loads through the real environment route.
#[rstest]
#[case::default("project-key", SshAccessSetting::ProjectKey)]
#[case::ephemeral("ephemeral", SshAccessSetting::Ephemeral)]
#[case::external("external", SshAccessSetting::External)]
fn ssh_access_mode_loads_from_the_environment(
    #[case] raw: &str,
    #[case] expected: SshAccessSetting,
) {
    let config = load_sync_from_vars(&[("MRIYA_SYNC_SSH_ACCESS", raw)])
        .expect("a documented mode should load");

    assert_eq!(config.ssh_access, expected);
    assert_eq!(config.ssh_access.as_str(), raw);
}

/// An unset mode defaults to `project-key`, and identities-only stays false.
#[test]
fn ssh_access_defaults_to_project_key_and_identities_only_off() {
    let config = load_sync_from_vars(&[]).expect("defaults should load");

    assert_eq!(config.ssh_access, SshAccessSetting::ProjectKey);
    assert!(!config.ssh_identities_only);
}

/// The identities-only flag loads through the real environment route.
#[test]
fn ssh_identities_only_loads_from_the_environment() {
    let config = load_sync_from_vars(&[("MRIYA_SYNC_SSH_IDENTITIES_ONLY", "true")])
        .expect("the flag should load");

    assert!(config.ssh_identities_only);
}

/// An unknown mode value is rejected by the loader rather than defaulted.
#[test]
fn an_invalid_ssh_access_mode_is_rejected() {
    let error = load_sync_from_vars(&[("MRIYA_SYNC_SSH_ACCESS", "sometimes")])
        .expect_err("an unknown mode must not load");

    assert!(
        error.contains("ssh_access") || error.contains("sometimes"),
        "the failure should name the setting or value: {error}"
    );
}

/// `ephemeral` with an identity file is refused, naming both settings.
#[test]
fn ephemeral_with_an_identity_file_is_refused_naming_both_settings() {
    let config = load_sync_from_vars(&[
        ("MRIYA_SYNC_SSH_ACCESS", "ephemeral"),
        ("MRIYA_SYNC_SSH_IDENTITY_FILE", "/keys/id_ed25519"),
    ])
    .expect("the conflicting values still parse");

    let error = config
        .validate()
        .expect_err("ephemeral with an identity file must not validate");

    assert_eq!(error, SyncError::SshAccessConflict);
    let message = error.to_string();
    for expected in [
        "ssh_access = ephemeral",
        "ssh_identity_file",
        "MRIYA_SYNC_SSH_IDENTITY_FILE",
        "MRIYA_SYNC_SSH_ACCESS",
    ] {
        assert!(
            message.contains(expected),
            "`{expected}` should appear in the conflict message: {message}"
        );
    }
}

/// `project-key` and `external` may still carry an identity file.
#[rstest]
#[case::project_key(SshAccessSetting::ProjectKey)]
#[case::external(SshAccessSetting::External)]
fn non_ephemeral_modes_accept_an_identity_file(#[case] mode: SshAccessSetting) {
    let config = SyncConfig {
        ssh_access: mode,
        ssh_identity_file: Some(String::from("/keys/id_ed25519")),
        ..load_sync_from_vars(&[]).expect("defaults should load")
    };

    config
        .validate()
        .expect("the mode and identity file are compatible");
}
