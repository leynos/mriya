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

/// The guest path field a relative-path refusal is expected to name.
#[derive(Clone, Copy)]
enum RelativePathField {
    /// `remote_path`.
    Remote,
    /// `volume_mount_path`.
    Mount,
}

/// Asserts that a relative path for `field` is refused with the variant naming it.
fn assert_relative_path_refused(base_config: SyncConfig, field: RelativePathField, value: &str) {
    let err = match field {
        RelativePathField::Remote => {
            let cfg = SyncConfig {
                remote_path: String::from(value),
                ..base_config
            };
            cfg.validate()
                .expect_err("a relative remote_path must be refused")
        }
        RelativePathField::Mount => {
            let cfg = SyncConfig {
                volume_mount_path: String::from(value),
                ..base_config
            };
            cfg.validate()
                .expect_err("a relative volume_mount_path must be refused")
        }
    };
    let rejected = match (field, err) {
        (RelativePathField::Remote, SyncError::RemotePathNotAbsolute { remote_path }) => {
            remote_path
        }
        (RelativePathField::Mount, SyncError::MountPathNotAbsolute { mount_path }) => mount_path,
        (_, other) => panic!("expected a relative-path refusal, got {other:?}"),
    };
    assert_eq!(rejected, value, "the refused value must be named");
}

/// A guest workspace path must be absolute, so `work` cannot be resolved
/// against the login directory and bypass the cache-mount comparison.
#[rstest]
#[case("work")]
#[case("../work")]
#[case("work/cache")]
fn sync_config_validation_rejects_a_relative_remote_path(
    base_config: SyncConfig,
    #[case] remote_path: &str,
) {
    assert_relative_path_refused(base_config, RelativePathField::Remote, remote_path);
}

/// A relative cache mount path would never match an absolute workspace in
/// the lexical cache-exclusion checks, so it must be refused.
#[rstest]
#[case("mriya")]
#[case(".")]
#[case("../cache")]
#[case("cache/mriya")]
fn sync_config_validation_rejects_a_relative_mount_path(
    base_config: SyncConfig,
    #[case] mount_path: &str,
) {
    assert_relative_path_refused(base_config, RelativePathField::Mount, mount_path);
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
