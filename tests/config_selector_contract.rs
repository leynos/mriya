//! Integration tests for the v0.12.0 explicit-selector contract.
//!
//! A non-empty `MRIYA_CONFIG_PATH` is a required configuration candidate, and
//! an `extends` chain is bounded. These tests drive the real loader with
//! injected sources, so they stay isolated from the process environment.

mod config_support;

use anyhow::{bail, ensure};
use config_support::{Workspace, path_text, shared_env};
use mriya::SyncConfig;
use ortho_config::OrthoConfig;

/// Loads `SyncConfig` through discovery with the supplied environment.
fn load_sync_with_env(workspace: &Workspace, vars: &[(&str, &str)]) -> anyhow::Result<SyncConfig> {
    let (discovery, merge) = shared_env(vars, &workspace.root);
    SyncConfig::load_from_iter_with_sources(["mriya"], discovery, merge)
        .map_err(|err| anyhow::anyhow!("sync configuration failed: {err}"))
}

/// A non-empty selector is a required candidate in `ortho_config` 0.12.0.
/// A missing file must fail rather than fall back to defaults.
#[test]
fn missing_selected_config_file_is_reported() -> anyhow::Result<()> {
    let workspace = Workspace::new()?;
    let missing = path_text(&workspace.root.join("missing.toml"));
    let vars = [
        ("HOME", workspace.home.as_str()),
        ("XDG_CONFIG_HOME", workspace.home.as_str()),
        ("XDG_CONFIG_DIRS", workspace.home.as_str()),
        ("MRIYA_CONFIG_PATH", missing.as_str()),
    ];

    let Err(err) = load_sync_with_env(&workspace, &vars) else {
        bail!("a missing selected file must not fall back to defaults");
    };
    let message = err.to_string();

    ensure!(
        message.contains(&missing),
        "error should name the selected path: {message}"
    );
    ensure!(
        message.contains("required configuration file not found"),
        "error should report the required selector failure: {message}"
    );
    Ok(())
}

/// The required selector wins over a valid automatic candidate: an absent
/// explicit path fails even when the pinned project file exists. The decoy
/// file is the automatic candidate a fallback would have loaded.
#[test]
fn missing_selected_config_file_fails_before_a_valid_project_file() -> anyhow::Result<()> {
    let workspace = Workspace::new()?;
    workspace.write("mriya.toml", "volume_mount_path = \"/decoy\"\n")?;
    let missing = path_text(&workspace.root.join("missing.toml"));
    let vars = [
        ("HOME", workspace.home.as_str()),
        ("XDG_CONFIG_HOME", workspace.home.as_str()),
        ("XDG_CONFIG_DIRS", workspace.home.as_str()),
        ("MRIYA_CONFIG_PATH", missing.as_str()),
    ];

    let Err(err) = load_sync_with_env(&workspace, &vars) else {
        bail!("the required selector must fail even when a project file exists");
    };
    let message = err.to_string();

    ensure!(
        message.contains(&missing),
        "error should name the selected path: {message}"
    );
    Ok(())
}

/// A relative selector is anchored to the injected working directory, so it
/// names the fixture's file rather than one under the process directory.
#[test]
fn relative_selected_config_path_is_anchored_to_the_pinned_directory() -> anyhow::Result<()> {
    let workspace = Workspace::new()?;
    workspace.write("mriya.toml", "volume_mount_path = \"/anchored\"\n")?;
    ensure!(
        workspace.config.as_str() == workspace.root.join("mriya.toml").as_str(),
        "the fixture config path should name the written project file"
    );
    let vars = [
        ("HOME", workspace.home.as_str()),
        ("XDG_CONFIG_HOME", workspace.home.as_str()),
        ("XDG_CONFIG_DIRS", workspace.home.as_str()),
        ("MRIYA_CONFIG_PATH", "mriya.toml"),
    ];

    let config = load_sync_with_env(&workspace, &vars)?;

    ensure!(
        config.volume_mount_path == "/anchored",
        "the relative selector should resolve inside the pinned directory, got {}",
        config.volume_mount_path
    );
    Ok(())
}

/// An empty selector selects nothing, so automatic discovery still reads the
/// pinned project file. The decoy proves which directory that is: the
/// fixture's, not the checkout the tests run from.
#[test]
fn empty_selected_config_path_still_reads_the_pinned_project_file() -> anyhow::Result<()> {
    let workspace = Workspace::new()?;
    workspace.write("mriya.toml", "volume_mount_path = \"/decoy\"\n")?;
    let vars = [
        ("HOME", workspace.home.as_str()),
        ("XDG_CONFIG_HOME", workspace.home.as_str()),
        ("XDG_CONFIG_DIRS", workspace.home.as_str()),
        ("MRIYA_CONFIG_PATH", ""),
    ];

    let config = load_sync_with_env(&workspace, &vars)?;

    ensure!(
        config.volume_mount_path == "/decoy",
        "the pinned project file should be read, got {}",
        config.volume_mount_path
    );
    Ok(())
}

/// v0.12.0 bounds an `extends` chain at `MAX_EXTENDS_DEPTH` files, counting
/// the starting file. A deeper chain must fail with the documented depth
/// error instead of being read without bound.
#[test]
fn extends_chain_over_the_limit_is_reported() -> anyhow::Result<()> {
    let workspace = Workspace::new()?;
    let depth = ortho_config::MAX_EXTENDS_DEPTH + 1;
    for index in 0..depth {
        let name = format!("level-{index}.toml");
        let contents = if index + 1 == depth {
            String::from("volume_mount_path = \"/deepest\"\n")
        } else {
            format!("extends = \"level-{}.toml\"\n", index + 1)
        };
        workspace.write(&name, &contents)?;
    }
    let selected = path_text(&workspace.root.join("level-0.toml"));
    let vars = [
        ("HOME", workspace.home.as_str()),
        ("XDG_CONFIG_HOME", workspace.home.as_str()),
        ("XDG_CONFIG_DIRS", workspace.home.as_str()),
        ("MRIYA_CONFIG_PATH", selected.as_str()),
    ];

    let Err(err) = load_sync_with_env(&workspace, &vars) else {
        bail!("a chain deeper than the limit must not load");
    };
    let message = err.to_string();

    ensure!(
        message.contains("extends chain exceeds the maximum depth of 64 files"),
        "error should report the documented depth limit: {message}"
    );
    Ok(())
}
