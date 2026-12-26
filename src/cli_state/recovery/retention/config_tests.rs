//! Configuration-layering tests for the cache volume recovery protects.
//!
//! The probe uses `ortho-config`'s injected discovery and merge sources, so it
//! proves the same precedence the run applies without reading the checkout or
//! the developer's own configuration.

use std::sync::Arc;

use camino::Utf8PathBuf;
use mriya::ScalewayConfig;
use ortho_config::{MapEnv, OrthoConfig as _, SharedEnvSource, SharedScanEnvSource};
use rstest::rstest;
use tempfile::TempDir;

use super::configured_volume_id;

/// One configuration-layering case for the effective cache volume.
#[derive(Clone, Copy)]
struct VolumeConfigCase {
    /// `default_volume_id` written to the configuration file, if any.
    file_volume: Option<&'static str>,
    /// `SCW_DEFAULT_VOLUME_ID` supplied through the environment, if any.
    env_volume: Option<&'static str>,
    /// Value the merged configuration and the helper must report.
    expected: Option<&'static str>,
}

#[rstest]
#[case::file_only(VolumeConfigCase {
    file_volume: Some("file-volume"),
    env_volume: None,
    expected: Some("file-volume"),
})]
#[case::env_only(VolumeConfigCase {
    file_volume: None,
    env_volume: Some("env-volume"),
    expected: Some("env-volume"),
})]
#[case::both_env_wins(VolumeConfigCase {
    file_volume: Some("file-volume"),
    env_volume: Some("env-volume"),
    expected: Some("env-volume"),
})]
fn the_effective_volume_follows_the_run_precedence(#[case] case: VolumeConfigCase) {
    let config = load_config(case);

    assert_eq!(
        config.default_volume_id.as_deref(),
        case.expected,
        "the merged configuration must apply the run's precedence"
    );
    assert_eq!(
        configured_volume_id(&config).as_deref(),
        case.expected,
        "cleanup protection must use the merged value"
    );
}

/// Loads `ScalewayConfig` from one hermetic file and environment layout.
fn load_config(case: VolumeConfigCase) -> ScalewayConfig {
    let temp = TempDir::new().expect("a temporary directory must be created");
    let root = Utf8PathBuf::from_path_buf(temp.path().to_path_buf())
        .expect("the temporary path must be UTF-8");
    let home = root.join("home");
    cap_std::fs_utf8::Dir::create_ambient_dir_all(&home, cap_std::ambient_authority())
        .expect("the fixture home must be created");
    // `Option::map_or_default` is still unstable on the pinned nightly that
    // the Whitaker suite compiles this crate with, so spell the fallback out.
    let volume_line = case.file_volume.map_or_else(String::new, |volume_id| {
        format!("default_volume_id = \"{volume_id}\"\n")
    });
    let contents =
        format!("secret_key = \"secret\"\ndefault_project_id = \"project\"\n{volume_line}");
    let dir = cap_std::fs_utf8::Dir::open_ambient_dir(&root, cap_std::ambient_authority())
        .expect("the fixture root must open");
    dir.write("mriya.toml", contents)
        .expect("the fixture configuration must be written");

    let mut vars = vec![
        ("HOME", home.as_str().to_owned()),
        ("XDG_CONFIG_HOME", home.as_str().to_owned()),
        ("XDG_CONFIG_DIRS", home.as_str().to_owned()),
    ];
    if let Some(volume_id) = case.env_volume {
        vars.push(("SCW_DEFAULT_VOLUME_ID", volume_id.to_owned()));
    }
    let env: MapEnv = vars.iter().fold(
        MapEnv::new().with_current_dir(&root),
        |map, (key, value)| map.with_var(*key, value.as_str()),
    );
    let shared = Arc::new(env);
    let discovery: SharedEnvSource = shared.clone();
    let merge: SharedScanEnvSource = shared;

    // The `OrthoConfig` discovery settings come from `ScalewayConfig`'s
    // attribute; the injected map supplies the working directory, the home
    // based candidates, and the environment layer.
    ScalewayConfig::load_from_iter_with_sources(["mriya"], discovery, merge)
        .expect("the injected configuration must load")
}
