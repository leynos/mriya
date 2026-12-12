//! Round-trip tests for the documented configuration sections.
//!
//! The derived loader merges a configuration file at its root, so the
//! `[scaleway]` and `[init]` tables need an explicit read (issue #195). These
//! tests write a real file through [`ConfigStore`] and read it back through
//! the same overlay the CLI loaders apply.

use camino::Utf8PathBuf;
use mriya::{ConfigStore, ConfigWriter, InitConfig, ScalewayConfig};
use ortho_config::ConfigDiscovery;
use tempfile::TempDir;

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

/// Builds a store whose discovery is confined to `dir`.
///
/// The injected environment points every platform and home directory inside
/// the temporary directory. Discovery otherwise reads the live environment and
/// could select a real `~/.config/mriya/mriya.toml`, so a forced write would
/// replace the developer's own configuration.
fn store_for(dir: &TempDir) -> Result<ConfigStore, String> { store_in(dir, None) }

/// Builds a store confined to `dir`, optionally selecting `name` explicitly.
fn store_in(dir: &TempDir, selected: Option<&str>) -> Result<ConfigStore, String> {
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
    if let Some(name) = selected {
        env = env.with_var(CONFIG_ENV_VAR, root.join(name).as_std_path());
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

/// Encodes one directory as an `XDG_CONFIG_DIRS` list.
///
/// The list is platform-separated. Unix refuses an entry containing a colon;
/// Windows quotes a semicolon so `split_paths` still reads it as one entry.
fn config_dirs_for(dir: &std::path::Path) -> Result<std::ffi::OsString, String> {
    std::env::join_paths([dir])
        .map_err(|error| format!("XDG_CONFIG_DIRS cannot encode {}: {error}", dir.display()))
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
fn write_named_config((dir, name): (&TempDir, &str), contents: &str) -> std::io::Result<()> {
    let root = Utf8PathBuf::from_path_buf(dir.path().to_path_buf())
        .map_err(|path| std::io::Error::other(format!("non-UTF-8 path: {}", path.display())))?;
    let handle = cap_std::fs_utf8::Dir::open_ambient_dir(&root, cap_std::ambient_authority())?;
    handle.write(name, contents)
}

/// Writes `contents` to the project configuration file.
fn write_config(dir: &TempDir, contents: &str) -> std::io::Result<()> {
    write_named_config((dir, CONFIG_FILE_NAME), contents)
}

/// Restricts the named configuration fixture to owner-only permissions.
///
/// The macOS forced-replacement check refuses a target that grants group or
/// other access, and a freshly written file follows the process umask. The
/// handle keeps the write inside the fixture directory rather than the
/// ambient filesystem.
#[cfg(unix)]
fn restrict_config_to_owner((dir, name): (&TempDir, &str)) -> std::io::Result<()> {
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

#[test]
fn volume_id_written_by_init_loads_for_run() {
    let dir = TempDir::new().expect("tempdir");
    let store = store_for(&dir).expect("store");
    let volume_id = "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee";

    store
        .write_volume_id(volume_id, true, None)
        .expect("write volume id");
    assert!(
        dir.path().join(CONFIG_FILE_NAME).is_file(),
        "the forced write must stay inside the temporary directory"
    );

    let env = empty_env();
    let loaded = config_without_volume()
        .with_file_volume_id(&store, &env, false)
        .expect("load config");
    assert_eq!(loaded.default_volume_id.as_deref(), Some(volume_id));
}

#[test]
fn an_environment_volume_id_wins_over_the_file() {
    let dir = TempDir::new().expect("tempdir");
    let store = store_for(&dir).expect("store");
    store
        .write_volume_id("aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee", true, None)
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
        Some("ffffffff-1111-2222-3333-444444444444")
    );
}

#[test]
fn an_explicit_cli_volume_id_is_not_overwritten_by_the_file() {
    let dir = TempDir::new().expect("tempdir");
    let store = store_for(&dir).expect("store");
    store
        .write_volume_id("aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee", true, None)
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
    restrict_config_to_owner((&dir, CONFIG_FILE_NAME)).expect("restrict config permissions");
    // This is the value the derived loader produces from the root-level key.
    let mut root_config = config_without_volume();
    root_config.default_volume_id = Some(String::from("old-root-value"));
    let root_loaded = root_config
        .with_file_volume_id(&store, &empty_env(), false)
        .expect("load config");
    assert_eq!(
        root_loaded.default_volume_id.as_deref(),
        Some("old-root-value")
    );

    store
        .write_volume_id("new-root-value", true, None)
        .expect("write volume id");
    let updated = config_without_volume()
        .with_file_volume_id(&store, &empty_env(), false)
        .expect("load config");
    assert_eq!(updated.default_volume_id.as_deref(), Some("new-root-value"));
}

/// The store edits TOML only, but a YAML configuration must still load.
#[test]
fn a_yaml_configuration_without_a_volume_id_still_loads() -> Result<(), String> {
    let dir = TempDir::new().map_err(|error| format!("tempdir: {error}"))?;
    let store = store_in(&dir, Some("mriya.yaml"))?;
    write_named_config((&dir, "mriya.yaml"), "default_zone: fr-par-1\n")
        .map_err(|error| format!("write config: {error}"))?;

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

/// Loads `[init]` settings from `contents`, starting from the loader's
/// root-level values, so a case can observe what the section overlay changes.
fn init_settings_with(
    contents: &str,
    root_size: u32,
    root_tier: &str,
) -> Result<InitConfig, String> {
    let dir = TempDir::new().map_err(|error| format!("tempdir: {error}"))?;
    let store = store_for(&dir)?;
    write_config(&dir, contents).map_err(|error| format!("write config: {error}"))?;
    InitConfig {
        volume_size_gb: root_size,
        volume_tier: root_tier.to_owned(),
    }
    .with_file_settings(&store, &empty_env())
    .map_err(|error| error.to_string())
}

#[test]
fn init_settings_load_from_the_documented_section() -> Result<(), String> {
    let loaded = init_settings_with(
        concat!(
            "[init]\n",
            "volume_size_gb = 42\n",
            "volume_tier = \"sbs_15k\"\n",
        ),
        20,
        "sbs_5k",
    )?;
    assert_init_settings(&loaded, 42, "sbs_15k")
}

/// Asserts the overlay produced `size` GB and `tier`.
fn assert_init_settings(loaded: &InitConfig, size: u32, tier: &str) -> Result<(), String> {
    if loaded.volume_size_gb != size {
        return Err(format!("expected {size} GB, got {}", loaded.volume_size_gb));
    }
    if loaded.volume_tier != tier {
        return Err(format!("expected {tier}, got {}", loaded.volume_tier));
    }
    Ok(())
}

/// The `[init]` section wins over a root-level value when both are present.
///
/// The loader supplies the root value; the overlay then applies the section,
/// matching the documented legacy precedence. An environment value keeps the
/// value the loader gave it, which the next test covers.
#[test]
fn an_init_section_value_wins_over_a_root_value() -> Result<(), String> {
    let loaded = init_settings_with(
        concat!(
            "volume_size_gb = 30\n",
            "volume_tier = \"sbs_5k\"\n",
            "[init]\n",
            "volume_size_gb = 42\n",
            "volume_tier = \"sbs_15k\"\n",
        ),
        30,
        "sbs_5k",
    )?;
    assert_init_settings(&loaded, 42, "sbs_15k")
}

#[test]
fn an_environment_size_wins_over_the_file() {
    let dir = TempDir::new().expect("tempdir");
    let store = store_for(&dir).expect("store");
    write_config(&dir, "[init]\nvolume_size_gb = 42\n").expect("write config");

    let mut env = mockable::MockEnv::new();
    env.expect_raw().returning(|key| match key {
        "MRIYA_INIT_VOLUME_SIZE_GB" => Ok(String::from("7")),
        _ => Err(std::env::VarError::NotPresent),
    });
    let loaded = InitConfig {
        volume_size_gb: 7,
        volume_tier: String::from("sbs_5k"),
    }
    .with_file_settings(&store, &env)
    .expect("load init config");
    assert_eq!(loaded.volume_size_gb, 7);
}

/// A Unix list separator cannot appear inside a fixture path.
#[cfg(unix)]
#[test]
fn config_dirs_refuse_the_platform_separator() {
    let path = std::path::Path::new(":");
    assert!(
        config_dirs_for(path).is_err(),
        "a path containing the list separator must be refused"
    );
}

/// A Windows drive path contains a colon, which is not the list separator
/// there, so it is accepted unchanged.
#[cfg(windows)]
#[test]
fn config_dirs_accept_a_windows_drive_path() {
    let path = std::path::Path::new(r"C:\Temp\mriya");
    let encoded = config_dirs_for(path).expect("a drive path has no list separator");
    assert_eq!(encoded, std::ffi::OsString::from(r"C:\Temp\mriya"));
}

/// A semicolon inside a Windows entry is quoted, not treated as a separator.
#[cfg(windows)]
#[test]
fn config_dirs_round_trip_a_windows_semicolon_path() {
    let path = std::path::Path::new(r"C:\Temp;outside");
    let encoded = config_dirs_for(path).expect("the Windows list encoding quotes a semicolon");
    let decoded = std::env::split_paths(&encoded).collect::<Vec<_>>();
    assert_eq!(decoded, vec![std::path::PathBuf::from(r"C:\Temp;outside")]);
}
