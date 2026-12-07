//! Shared fixtures for configuration-store tests.
//!
//! The fixture builds a store whose discovery sees only a temporary directory,
//! so a developer's own `MRIYA_CONFIG_PATH`, project file, or XDG directories
//! cannot redirect a write onto a real file.

use std::sync::Arc;

use anyhow::Context as _;
use camino::{Utf8Path, Utf8PathBuf};
use ortho_config::{ConfigDiscovery, MapEnv};
use rstest::fixture;
use tempfile::TempDir;

use super::{
    APP_NAME,
    CONFIG_ENV_VAR,
    CONFIG_FILE_NAME,
    ConfigStore,
    DOTFILE_NAME,
    PROJECT_FILE_NAME,
};

/// A store plus the temporary directory and path it edits.
pub(super) struct ConfigFixture {
    pub(super) _tmp: TempDir,
    pub(super) path: Utf8PathBuf,
    pub(super) store: ConfigStore,
}

/// Builds a store for the fixture's empty temporary directory.
#[fixture]
pub(super) fn config_fixture() -> anyhow::Result<ConfigFixture> {
    let tmp = TempDir::new().context("failed to create tempdir")?;
    let path = temp_config_path(&tmp)?;
    let store = ConfigStore::with_discovery(discovery_for_path(&path)?);
    Ok(ConfigFixture {
        _tmp: tmp,
        path,
        store,
    })
}

/// Builds discovery that sees only the fixture directory.
///
/// The environment is injected rather than read from the process, so a
/// developer's `MRIYA_CONFIG_PATH` or platform configuration directory cannot
/// redirect a `write_volume_id` call onto a real file. Selecting the fixture
/// path explicitly also keeps project-file discovery from walking upward.
pub(super) fn discovery_for_path(path: &Utf8Path) -> anyhow::Result<ConfigDiscovery> {
    let root = path
        .parent()
        .context("temp path should have a parent directory")?;
    // No explicit-path variable is injected: leaving it unset lets the
    // fixture's project root be the final candidate, which is where the store
    // falls back when no file exists yet. HOME and the XDG directories point
    // at the fixture so a developer's real configuration cannot be read.
    let env = Arc::new(
        MapEnv::new()
            .with_var("HOME", root.as_str())
            .with_var("XDG_CONFIG_HOME", root.as_str())
            .with_var("XDG_CONFIG_DIRS", root.as_str()),
    );
    Ok(ConfigDiscovery::builder(APP_NAME)
        .env_var(CONFIG_ENV_VAR)
        .config_file_name(CONFIG_FILE_NAME)
        .dotfile_name(DOTFILE_NAME)
        .project_file_name(PROJECT_FILE_NAME)
        .env_source(env)
        .clear_project_roots()
        .add_project_root(root)
        .build())
}

/// Returns the fixture's `mriya.toml` path as UTF-8.
pub(super) fn temp_config_path(tmp: &TempDir) -> anyhow::Result<Utf8PathBuf> {
    Utf8PathBuf::from_path_buf(tmp.path().join("mriya.toml"))
        .map_err(|path| anyhow::anyhow!("temp path should be utf8: {}", path.display()))
}

/// Builds a store whose discovery selects `name` inside `root`, with the
/// fixture root as the only working directory and XDG location.
pub(super) fn store_selecting(root: &Utf8Path, name: &str) -> ConfigStore {
    let selected = root.join(name);
    let env = Arc::new(
        MapEnv::new()
            .with_var(CONFIG_ENV_VAR, selected.as_str())
            .with_current_dir(root)
            .with_var("HOME", root.as_str())
            .with_var("XDG_CONFIG_HOME", root.as_str())
            .with_var("XDG_CONFIG_DIRS", root.as_str()),
    );
    let discovery = ConfigDiscovery::builder(APP_NAME)
        .env_var(CONFIG_ENV_VAR)
        .config_file_name(CONFIG_FILE_NAME)
        .dotfile_name(DOTFILE_NAME)
        .project_file_name(PROJECT_FILE_NAME)
        .env_source(env)
        .clear_project_roots()
        .add_project_root(root)
        .build();
    ConfigStore::with_discovery(discovery)
}
