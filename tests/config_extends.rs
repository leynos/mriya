//! Integration tests for volume IDs inherited through `extends`.
//!
//! A child configuration can inherit `default_volume_id` from a parent file.
//! The store reads the effective value for init checks and binds a forced
//! replacement to that inherited value, so a concurrent parent edit cannot
//! publish over an unchecked legacy volume.

mod config_support;

use std::sync::Arc;

use anyhow::{Context as _, bail, ensure};
use camino::Utf8Path;
use cap_std::ambient_authority;
use config_support::Workspace;
use mriya::{ConfigStore, ConfigWriter, ExpectedPrevious, ScalewayConfig, VolumeConfigError};
use ortho_config::{ConfigDiscovery, MapEnv, OrthoConfig};

/// Builds the map alone, so discovery and loading share the injected layout.
fn env_map(vars: &[(&str, &str)]) -> MapEnv {
    vars.iter().fold(MapEnv::new(), |map, (key, value)| {
        map.with_var(*key, *value)
    })
}

/// Builds a store whose discovery sees only the fixture layout.
fn store_for(workspace: &Workspace) -> ConfigStore {
    let env = Arc::new(
        env_map(&[("MRIYA_CONFIG_PATH", workspace.config.as_str())])
            .with_current_dir(&workspace.root),
    );
    let discovery = ConfigDiscovery::builder("mriya")
        .env_var("MRIYA_CONFIG_PATH")
        .config_file_name("mriya.toml")
        .dotfile_name(".mriya.toml")
        .project_file_name("mriya.toml")
        .env_source(env)
        .clear_project_roots()
        .add_project_root(&workspace.root)
        .build();
    ConfigStore::with_discovery(discovery)
}

/// Loads `ScalewayConfig` through the same injected layout the store sees.
fn load_scaleway(workspace: &Workspace) -> anyhow::Result<ScalewayConfig> {
    let vars = [
        ("HOME", workspace.home.as_str()),
        ("MRIYA_CONFIG_PATH", workspace.config.as_str()),
    ];
    let env = Arc::new(env_map(&vars).with_current_dir(&workspace.root));
    ScalewayConfig::load_from_iter_with_sources(["mriya"], env.clone(), env)
        .map_err(|err| anyhow::anyhow!("scaleway configuration failed: {err}"))
}

/// Writes `contents` at an arbitrary fixture path, creating its parent.
fn write_at(path: &Utf8Path, contents: &str) -> anyhow::Result<()> {
    let parent = path
        .parent()
        .context("fixture path should have a parent directory")?;
    cap_std::fs_utf8::Dir::create_ambient_dir_all(parent, ambient_authority())
        .context("create fixture directory")?;
    let dir = cap_std::fs_utf8::Dir::open_ambient_dir(parent, ambient_authority())
        .context("open fixture directory")?;
    let name = path
        .file_name()
        .context("fixture path should have a file name")?;
    dir.write(name, contents)
        .with_context(|| format!("write {path}"))
}

/// Reads the fixture's project file as text.
fn read_config(workspace: &Workspace) -> anyhow::Result<String> {
    cap_std::fs_utf8::Dir::open_ambient_dir(&workspace.root, ambient_authority())
        .context("open fixture root")?
        .read_to_string("mriya.toml")
        .context("read fixture project file")
}

/// A forced write whose check saw an inherited ID succeeds while the inherited
/// ID is unchanged, and the child gains its own root key.
#[cfg(unix)]
#[test]
fn a_forced_write_accepts_an_unchanged_inherited_volume_id() -> anyhow::Result<()> {
    let workspace = Workspace::new()?;
    write_at(
        &workspace.root.join("parent.toml"),
        concat!(
            "secret_key = \"secret\"\n",
            "default_project_id = \"project\"\n",
            "default_volume_id = \"parent-volume\"\n"
        ),
    )?;
    workspace.write("mriya.toml", "extends = \"parent.toml\"\n")?;
    let store = store_for(&workspace);

    let outcome = store
        .write_volume_id(
            "child-volume",
            true,
            ExpectedPrevious::Configured("parent-volume"),
        )
        .context("an unchanged inherited ID should permit the replacement")?;
    ensure!(
        outcome.path().as_str() == workspace.config,
        "store should write the child file, wrote {outcome:?}"
    );
    let config = load_scaleway(&workspace)?;
    ensure!(
        config.default_volume_id.as_deref() == Some("child-volume"),
        "the child value should override the inherited one, got {:?}",
        config.default_volume_id
    );
    Ok(())
}

/// A parent ID changed after the legacy check is refused by the locked write,
/// so a legacy volume cannot be replaced through an inherited ID.
#[cfg(unix)]
#[test]
fn a_forced_write_refuses_an_inherited_id_that_changed_after_the_check() -> anyhow::Result<()> {
    let workspace = Workspace::new()?;
    let parent = workspace.root.join("parent.toml");
    write_at(
        &parent,
        concat!(
            "secret_key = \"secret\"\n",
            "default_project_id = \"project\"\n",
            "default_volume_id = \"parent-volume\"\n"
        ),
    )?;
    workspace.write("mriya.toml", "extends = \"parent.toml\"\n")?;
    let store = store_for(&workspace);
    write_at(
        &parent,
        concat!(
            "secret_key = \"secret\"\n",
            "default_project_id = \"project\"\n",
            "default_volume_id = \"legacy-parent-volume\"\n"
        ),
    )?;

    let Err(err) = store.write_volume_id(
        "child-volume",
        true,
        ExpectedPrevious::Configured("parent-volume"),
    ) else {
        bail!("a changed inherited ID must refuse the replacement");
    };
    let VolumeConfigError::ChangedSinceCheck {
        expected, actual, ..
    } = err
    else {
        bail!("expected ChangedSinceCheck, got {err:?}");
    };
    ensure!(
        expected.as_deref() == Some("parent-volume"),
        "the error should name the checked ID: {expected:?}"
    );
    ensure!(
        actual.as_deref() == Some("legacy-parent-volume"),
        "the error should name the effective changed ID: {actual:?}"
    );
    let child = read_config(&workspace)?;
    ensure!(
        child.contains("extends"),
        "the child must be left untouched, got {child:?}"
    );
    Ok(())
}

/// A legacy ID inherited through `extends` is detected when no child ID is
/// recorded, so an unforced init keeps refusing to replace it.
#[test]
fn current_volume_id_detects_an_inherited_legacy_section() -> anyhow::Result<()> {
    let workspace = Workspace::new()?;
    write_at(
        &workspace.root.join("parent.toml"),
        "[scaleway]\ndefault_volume_id = \"inherited-legacy\"\n",
    )?;
    workspace.write("mriya.toml", "extends = \"parent.toml\"\n")?;
    let store = store_for(&workspace);

    let volume_id = store
        .current_volume_id()
        .context("read the inherited legacy id")?;
    ensure!(
        volume_id.as_deref() == Some("inherited-legacy"),
        "unexpected volume id: {volume_id:?}"
    );
    Ok(())
}
