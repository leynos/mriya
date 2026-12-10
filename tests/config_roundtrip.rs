//! Round-trip tests for the documented configuration sections.
//!
//! The derived loader merges a configuration file at its root, so the
//! `[scaleway]` and `[init]` tables need an explicit read (issue #195). These
//! tests write a real file through [`ConfigStore`] and read it back through
//! the same overlay the CLI loaders apply.

use camino::Utf8PathBuf;
use mriya::{
    ConfigStore,
    ConfigWriter,
    ExpectedPrevious,
    InitConfig,
    ScalewayConfig,
    init_config_with_file_settings,
};
use ortho_config::ConfigDiscovery;
use rstest::rstest;
use tempfile::TempDir;

#[path = "config_roundtrip/config_dirs.rs"]
mod config_dirs;
use config_dirs::config_dirs_for;

/// Application name used by the production discovery settings.
const APP_NAME: &str = "mriya";
/// Environment variable that overrides the configuration path.
const CONFIG_ENV_VAR: &str = "MRIYA_CONFIG_PATH";
/// File name searched for in the configuration directories.
const CONFIG_FILE_NAME: &str = "mriya.toml";
/// Hidden file name searched for in the home directory.
const DOTFILE_NAME: &str = ".mriya.toml";
/// File name searched for in the project directory.
const PROJECT_FILE_NAME: &str = "mriya.toml";

/// A configuration file written inside the fixture directory.
#[derive(Clone, Copy)]
struct ConfigContents<'a> {
    /// File name relative to the fixture directory.
    name: &'a str,
    /// TOML or YAML document text.
    contents: &'a str,
}

impl<'a> ConfigContents<'a> {
    /// A project `mriya.toml` holding `contents`.
    const fn project(contents: &'a str) -> Self {
        Self {
            name: CONFIG_FILE_NAME,
            contents,
        }
    }
}

/// Builds a store whose discovery is confined to `dir`.
///
/// The injected environment points every platform and home directory inside
/// the temporary directory. Discovery otherwise reads the live environment and
/// could select a real `~/.config/mriya/mriya.toml`, so a forced write would
/// replace the developer's own configuration.
fn store_for(dir: &TempDir) -> Result<ConfigStore, String> { store_in(dir, None) }

/// Builds a store confined to `dir`, optionally selecting `name` explicitly.
fn store_in(dir: &TempDir, selected: Option<ConfigContents<'_>>) -> Result<ConfigStore, String> {
    let root = Utf8PathBuf::from_path_buf(dir.path().to_path_buf())
        .map_err(|path| format!("temp path is not UTF-8: {}", path.display()))?;
    let config_dir = root.join("config");
    let config_home = root.join("home");
    // `XDG_CONFIG_DIRS` is a platform-separated list. On Unix a temporary
    // path containing a colon cannot be encoded and is refused; on Windows a
    // semicolon is quoted so the path stays one entry, and a colon in a drive
    // path is not a separator at all.
    let config_dirs = config_dirs_for(config_dir.as_std_path())?;
    let mut env = ortho_config::MapEnv::new()
        .with_current_dir(root.as_std_path())
        .with_var("XDG_CONFIG_HOME", config_home.as_std_path())
        .with_var("XDG_CONFIG_DIRS", config_dirs)
        .with_var("HOME", root.join("home").as_std_path());
    if let Some(config) = selected {
        env = env.with_var(CONFIG_ENV_VAR, root.join(config.name).as_std_path());
    }
    let env_source = std::sync::Arc::new(env);
    let discovery = ConfigDiscovery::builder(APP_NAME)
        .env_var(CONFIG_ENV_VAR)
        .env_source(env_source)
        .config_file_name(CONFIG_FILE_NAME)
        .dotfile_name(DOTFILE_NAME)
        .project_file_name(PROJECT_FILE_NAME)
        .clear_project_roots()
        .add_project_root(root.clone())
        .build();
    // Prove confinement rather than assuming it: every candidate the store
    // could select must sit inside the temporary directory, so a forced write
    // cannot replace a developer's configuration.
    for candidate in discovery.utf8_candidates() {
        if !candidate.starts_with(&root) {
            return Err(format!(
                "discovery candidate escapes the fixture: {candidate}"
            ));
        }
    }
    Ok(ConfigStore::with_discovery(discovery))
}

/// Builds a Scaleway configuration with no volume ID.
fn config_without_volume() -> ScalewayConfig {
    ScalewayConfig {
        access_key: None,
        secret_key: String::from("dummy"),
        default_organization_id: None,
        default_project_id: String::from("11111111-2222-3333-4444-555555555555"),
        default_zone: String::from("fr-par-1"),
        default_instance_type: String::from("DEV1-S"),
        default_image: String::from("Ubuntu 24.04 Noble Numbat"),
        default_architecture: String::from("x86_64"),
        default_volume_id: None,
        boot_volume_type: None,
        boot_volume_size_gb: None,
        cloud_init_user_data: None,
        cloud_init_user_data_file: None,
    }
}

/// Writes `contents` to `name` in the fixture directory.
fn write_named_config(dir: &TempDir, config: ConfigContents<'_>) -> std::io::Result<()> {
    let root = Utf8PathBuf::from_path_buf(dir.path().to_path_buf())
        .map_err(|path| std::io::Error::other(format!("non-UTF-8 path: {}", path.display())))?;
    let handle = cap_std::fs_utf8::Dir::open_ambient_dir(&root, cap_std::ambient_authority())?;
    handle.write(config.name, config.contents)
}

/// Writes `contents` to the project configuration file.
fn write_config(dir: &TempDir, contents: &str) -> std::io::Result<()> {
    write_named_config(dir, ConfigContents::project(contents))
}

/// Restricts the named configuration fixture to owner-only permissions.
///
/// The macOS forced-replacement check refuses a target that grants group or
/// other access, and a freshly written file follows the process umask. The
/// handle keeps the write inside the fixture directory rather than the
/// ambient filesystem.
#[cfg(unix)]
fn restrict_config_to_owner(dir: &TempDir, name: &str) -> std::io::Result<()> {
    use cap_std::fs::PermissionsExt as _;

    let root = Utf8PathBuf::from_path_buf(dir.path().to_path_buf())
        .map_err(|path| std::io::Error::other(format!("non-UTF-8 path: {}", path.display())))?;
    let handle = cap_std::fs_utf8::Dir::open_ambient_dir(&root, cap_std::ambient_authority())?;
    handle.set_permissions(name, cap_std::fs::Permissions::from_mode(0o600))
}

/// Builds an environment with no variables set.
fn empty_env() -> mockable::MockEnv {
    let mut env = mockable::MockEnv::new();
    env.expect_raw()
        .returning(|_| Err(std::env::VarError::NotPresent));
    env.expect_all().returning(std::collections::HashMap::new);
    env
}

/// Builds an empty environment for the init settings overlay, whose lookup
/// scans keys without decoding unrelated non-UTF-8 values.
fn empty_scan_env() -> ortho_config::MapEnv { ortho_config::MapEnv::new() }

#[test]
fn volume_id_written_by_init_loads_for_run() {
    let dir = TempDir::new().expect("tempdir");
    let store = store_for(&dir).expect("store");
    let volume_id = "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee";

    store
        .write_volume_id(volume_id, true, ExpectedPrevious::Unbound)
        .expect("write volume id");
    assert!(
        dir.path().join(CONFIG_FILE_NAME).is_file(),
        "the forced write must stay inside the temporary directory"
    );

    let env = empty_env();
    let loaded = config_without_volume()
        .with_file_volume_id(&store, &env, false)
        .expect("load config");
    assert_eq!(
        loaded.default_volume_id.as_deref(),
        Some(volume_id),
        "a volume ID written by init must load back for run"
    );
}

#[test]
fn an_environment_volume_id_wins_over_the_file() {
    let dir = TempDir::new().expect("tempdir");
    let store = store_for(&dir).expect("store");
    store
        .write_volume_id(
            "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee",
            true,
            ExpectedPrevious::Unbound,
        )
        .expect("write volume id");

    let mut env = mockable::MockEnv::new();
    env.expect_raw().returning(|key| match key {
        "SCW_DEFAULT_VOLUME_ID" => Ok(String::from("ffffffff-1111-2222-3333-444444444444")),
        _ => Err(std::env::VarError::NotPresent),
    });
    env.expect_all().returning(|| {
        std::collections::HashMap::from([(
            String::from("SCW_DEFAULT_VOLUME_ID"),
            String::from("ffffffff-1111-2222-3333-444444444444"),
        )])
    });
    let mut config = config_without_volume();
    config.default_volume_id = Some(String::from("ffffffff-1111-2222-3333-444444444444"));
    let loaded = config
        .with_file_volume_id(&store, &env, false)
        .expect("load config");
    assert_eq!(
        loaded.default_volume_id.as_deref(),
        Some("ffffffff-1111-2222-3333-444444444444"),
        "an environment volume ID must win over the file"
    );
}

#[test]
fn an_explicit_cli_volume_id_is_not_overwritten_by_the_file() {
    let dir = TempDir::new().expect("tempdir");
    let store = store_for(&dir).expect("store");
    store
        .write_volume_id(
            "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee",
            true,
            ExpectedPrevious::Unbound,
        )
        .expect("write volume id");

    let mut config = config_without_volume();
    config.default_volume_id = Some(String::from("ffffffff-1111-2222-3333-444444444444"));
    let loaded = config
        .with_file_volume_id(&store, &empty_env(), true)
        .expect("load config");
    assert_eq!(
        loaded.default_volume_id.as_deref(),
        Some("ffffffff-1111-2222-3333-444444444444"),
        "the documented CLI precedence must survive the file lookup"
    );
}

#[test]
fn a_forced_init_replaces_a_root_level_volume_id() {
    let dir = TempDir::new().expect("tempdir");
    let store = store_for(&dir).expect("store");
    // The derived loader reads the root-level key, so a user may already have
    // one there; `mriya init` replaces that same key.
    write_config(&dir, "default_volume_id = \"old-root-value\"\n").expect("write config");
    #[cfg(unix)]
    restrict_config_to_owner(&dir, CONFIG_FILE_NAME).expect("restrict config permissions");
    // This is the value the derived loader produces from the root-level key.
    let mut root_config = config_without_volume();
    root_config.default_volume_id = Some(String::from("old-root-value"));
    let root_loaded = root_config
        .with_file_volume_id(&store, &empty_env(), false)
        .expect("load config");
    assert_eq!(
        root_loaded.default_volume_id.as_deref(),
        Some("old-root-value"),
        "the loader must supply the existing root-level value before the write"
    );

    store
        .write_volume_id("new-root-value", true, ExpectedPrevious::Unbound)
        .expect("write volume id");
    let updated = config_without_volume()
        .with_file_volume_id(&store, &empty_env(), false)
        .expect("load config");
    assert_eq!(
        updated.default_volume_id.as_deref(),
        Some("new-root-value"),
        "a forced init must replace the root-level volume ID"
    );
}

/// The store edits TOML only, but a YAML configuration must still load.
#[test]
fn a_yaml_configuration_without_a_volume_id_still_loads() -> Result<(), String> {
    let dir = TempDir::new().map_err(|error| format!("tempdir: {error}"))?;
    let yaml = ConfigContents {
        name: "mriya.yaml",
        contents: "default_zone: fr-par-1\n",
    };
    let store = store_in(&dir, Some(yaml))?;
    write_named_config(&dir, yaml).map_err(|error| format!("write config: {error}"))?;

    let loaded = config_without_volume()
        .with_file_volume_id(&store, &empty_env(), false)
        .map_err(|error| error.to_string())?;

    if loaded.default_volume_id.is_some() {
        return Err(format!(
            "a YAML file must not be rejected by the TOML-only store: {loaded:?}"
        ));
    }
    Ok(())
}

/// Root-level `[init]` values the section overlay starts from.
#[derive(Clone, Copy)]
struct RootInit<'a> {
    /// Root volume size in gigabytes.
    size_gb: u32,
    /// Root volume performance tier.
    tier: &'a str,
}

/// Loads `[init]` settings from `contents`, starting from `root`, so a case
/// can observe what the section overlay changes.
fn init_settings_with(contents: &str, root: RootInit<'_>) -> Result<InitConfig, String> {
    let dir = TempDir::new().map_err(|error| format!("tempdir: {error}"))?;
    let store = store_for(&dir)?;
    write_config(&dir, contents).map_err(|error| format!("write config: {error}"))?;
    init_config_with_file_settings(
        InitConfig {
            volume_size_gb: root.size_gb,
            volume_tier: root.tier.to_owned(),
        },
        &store,
        &empty_scan_env(),
    )
    .map_err(|error| error.to_string())
}

/// The documented `[init]` precedence, whether or not a root value exists.
///
/// The loader supplies any root value; the overlay then applies the section,
/// so the section size and tier win. One case supplies only the section, the
/// other a conflicting root value, and both exercise the same overlay.
#[rstest]
#[case::section_only(
    concat!(
        "[init]\n",
        "volume_size_gb = 42\n",
        "volume_tier = \"sbs_15k\"\n",
    ),
    20,
    "sbs_5k",
)]
#[case::conflicting_root(
    concat!(
        "volume_size_gb = 30\n",
        "volume_tier = \"sbs_5k\"\n",
        "[init]\n",
        "volume_size_gb = 42\n",
        "volume_tier = \"sbs_15k\"\n",
    ),
    30,
    "sbs_5k",
)]
fn an_init_section_value_wins_over_a_root_value(
    #[case] contents: &str,
    #[case] root_size: u32,
    #[case] root_tier: &str,
) {
    let root = RootInit {
        size_gb: root_size,
        tier: root_tier,
    };
    let loaded = init_settings_with(contents, root).expect("the section overlay should load");
    assert_eq!(loaded.volume_size_gb, 42, "the section size should win");
    assert_eq!(loaded.volume_tier, "sbs_15k", "the section tier should win");
}

#[test]
fn an_environment_size_wins_over_the_file() {
    let dir = TempDir::new().expect("tempdir");
    let store = store_for(&dir).expect("store");
    write_config(&dir, "[init]\nvolume_size_gb = 42\n").expect("write config");

    let env = ortho_config::MapEnv::new().with_var("MRIYA_INIT_VOLUME_SIZE_GB", "7");
    let loaded = init_config_with_file_settings(
        InitConfig {
            volume_size_gb: 7,
            volume_tier: String::from("sbs_5k"),
        },
        &store,
        &env,
    )
    .expect("load init config");
    assert_eq!(
        loaded.volume_size_gb, 7,
        "an environment size must win over the file value"
    );
}
