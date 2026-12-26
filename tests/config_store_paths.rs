//! Integration tests for configuration-store target identity.
//!
//! The store edits files through UTF-8 paths. A selected native path that
//! cannot be represented as UTF-8 must be refused explicitly rather than
//! replaced with a lossy path that may name a different file.

mod config_support;

#[cfg(unix)]
use std::sync::Arc;

use anyhow::{Context as _, bail, ensure};
use cap_std::ambient_authority;
use config_support::{Workspace, shared_env};
use mriya::{ConfigStore, ConfigWriter, ExpectedPrevious, ScalewayConfig, VolumeConfigError};
#[cfg(unix)]
use ortho_config::MapEnv;
use ortho_config::{ConfigDiscovery, OrthoConfig as _};
use rstest::rstest;

/// A selected path that is not valid UTF-8 cannot be edited through the
/// store's UTF-8 filesystem API. The store refuses explicitly instead of
/// writing a lossy path that may name a different file.
#[cfg(unix)]
#[test]
fn store_refuses_a_non_utf8_selected_path() -> anyhow::Result<()> {
    use std::{ffi::OsStr, os::unix::ffi::OsStrExt as _};

    let workspace = Workspace::new()?;
    workspace.write("mriya.toml", "default_volume_id = \"project\"\n")?;
    let name = OsStr::from_bytes(b"mriya-\xff.toml");
    let root = workspace.root.as_std_path();
    let dir = cap_std::fs::Dir::open_ambient_dir(root, ambient_authority())
        .context("open fixture root")?;
    dir.write(name, "default_volume_id = \"legacy\"\n")
        .context("write non-UTF-8 fixture")?;
    let selected = root.join(name);
    let env = Arc::new(
        MapEnv::new()
            .with_var("MRIYA_CONFIG_PATH", selected.as_os_str())
            .with_current_dir(root)
            .with_var("HOME", workspace.home.as_str())
            .with_var("XDG_CONFIG_HOME", workspace.home.as_str())
            .with_var("XDG_CONFIG_DIRS", workspace.home.as_str()),
    );
    let discovery = ConfigDiscovery::builder("mriya")
        .env_var("MRIYA_CONFIG_PATH")
        .config_file_name("mriya.toml")
        .dotfile_name(".mriya.toml")
        .project_file_name("mriya.toml")
        .env_source(env)
        .clear_project_roots()
        .add_project_root(root)
        .build();
    let store = ConfigStore::with_discovery(discovery);

    let Err(err) = store.write_volume_id("volume-123", true, ExpectedPrevious::Unbound) else {
        bail!("a non-UTF-8 selected path must be refused");
    };
    ensure!(
        matches!(err, VolumeConfigError::NonUtf8Path),
        "expected NonUtf8Path, got {err:?}"
    );
    let project = read_config(&workspace)?;
    ensure!(
        project.contains("project"),
        "the project file must be left untouched, got {project:?}"
    );
    Ok(())
}

/// The read-only lookup reads the native non-UTF-8 selected path, so the
/// loader's accepted configuration still resolves its recorded ID while the
/// write path keeps refusing that path.
#[cfg(unix)]
#[test]
fn store_reads_a_non_utf8_selected_path() -> anyhow::Result<()> {
    use std::{ffi::OsStr, os::unix::ffi::OsStrExt as _};

    let workspace = Workspace::new()?;
    let name = OsStr::from_bytes(b"mriya-\xff.toml");
    let root = workspace.root.as_std_path();
    let dir = cap_std::fs::Dir::open_ambient_dir(root, ambient_authority())
        .context("open fixture root")?;
    dir.write(name, "default_volume_id = \"native-volume\"\n")
        .context("write non-UTF-8 fixture")?;
    let selected = root.join(name);
    let env = Arc::new(
        MapEnv::new()
            .with_var("MRIYA_CONFIG_PATH", selected.as_os_str())
            .with_current_dir(root)
            .with_var("HOME", workspace.home.as_str())
            .with_var("XDG_CONFIG_HOME", workspace.home.as_str())
            .with_var("XDG_CONFIG_DIRS", workspace.home.as_str()),
    );
    let discovery = ConfigDiscovery::builder("mriya")
        .env_var("MRIYA_CONFIG_PATH")
        .config_file_name("mriya.toml")
        .dotfile_name(".mriya.toml")
        .project_file_name("mriya.toml")
        .env_source(env)
        .clear_project_roots()
        .add_project_root(root)
        .build();
    let store = ConfigStore::with_discovery(discovery);

    let volume_id = store
        .current_volume_id()
        .context("read non-UTF-8 configuration")?;
    ensure!(
        volume_id.as_deref() == Some("native-volume"),
        "unexpected volume id: {volume_id:?}"
    );
    let Err(err) = store.write_volume_id("volume-123", true, ExpectedPrevious::Unbound) else {
        bail!("a non-UTF-8 selected path must stay refused for writes");
    };
    ensure!(
        matches!(err, VolumeConfigError::NonUtf8Path),
        "expected NonUtf8Path, got {err:?}"
    );
    Ok(())
}

/// A symlinked write target is refused by the preflight without touching its
/// referent, so init can reject it before allocating resources.
#[cfg(unix)]
#[test]
fn preflight_refuses_a_symlinked_write_target() -> anyhow::Result<()> {
    let workspace = Workspace::new()?;
    workspace.write("real.toml", "default_volume_id = \"target\"\n")?;
    let link = workspace.root.join("mriya.toml");
    std::os::unix::fs::symlink(
        workspace.root.join("real.toml").as_std_path(),
        link.as_std_path(),
    )
    .context("create symlinked config")?;
    let vars = [
        ("HOME", workspace.home.as_str()),
        ("XDG_CONFIG_HOME", workspace.home.as_str()),
        ("XDG_CONFIG_DIRS", workspace.home.as_str()),
        ("MRIYA_CONFIG_PATH", workspace.config.as_str()),
    ];
    let (discovery_env, _merge) = shared_env(&vars, &workspace.root);
    let discovery = ConfigDiscovery::builder("mriya")
        .env_var("MRIYA_CONFIG_PATH")
        .config_file_name("mriya.toml")
        .dotfile_name(".mriya.toml")
        .project_file_name("mriya.toml")
        .env_source(discovery_env)
        .clear_project_roots()
        .add_project_root(&workspace.root)
        .build();
    let store = ConfigStore::with_discovery(discovery);

    let Err(err) = store.preflight_write() else {
        bail!("a symlinked write target must fail preflight");
    };
    ensure!(
        matches!(err, VolumeConfigError::Symlinked { ref path } if path == &workspace.root.join("mriya.toml")),
        "expected Symlinked, got {err:?}"
    );
    let real = cap_std::fs_utf8::Dir::open_ambient_dir(&workspace.root, ambient_authority())
        .context("open fixture root")?
        .read_to_string("real.toml")
        .context("read referent")?;
    ensure!(real.contains("target"), "the referent must be untouched");
    Ok(())
}

/// Reads the fixture's project file as text.
fn read_config(workspace: &Workspace) -> anyhow::Result<String> {
    cap_std::fs_utf8::Dir::open_ambient_dir(&workspace.root, ambient_authority())
        .context("open fixture root")?
        .read_to_string("mriya.toml")
        .context("read project file")
}

/// A broken automatic candidate is a discovery error, not absence. The store
/// must not overwrite a file the loader could not read.
#[test]
fn store_refuses_a_broken_automatic_config_file() -> anyhow::Result<()> {
    let workspace = Workspace::new()?;
    workspace.write(
        "mriya.toml",
        concat!(
            "extends = \"missing-parent.toml\"\n",
            "secret_key = \"secret\"\n",
            "default_project_id = \"project\"\n"
        ),
    )?;
    let vars = [
        ("HOME", workspace.home.as_str()),
        ("XDG_CONFIG_HOME", workspace.home.as_str()),
        ("XDG_CONFIG_DIRS", workspace.home.as_str()),
    ];
    let (discovery_env, merge_env) = shared_env(&vars, &workspace.root);
    let loader_env = discovery_env.clone();
    let discovery = ConfigDiscovery::builder("mriya")
        .env_var("MRIYA_CONFIG_PATH")
        .config_file_name("mriya.toml")
        .dotfile_name(".mriya.toml")
        .project_file_name("mriya.toml")
        .env_source(discovery_env)
        .clear_project_roots()
        .add_project_root(&workspace.root)
        .build();
    let store = ConfigStore::with_discovery(discovery);
    let before = read_config(&workspace)?;

    let Err(err) = store.write_volume_id("volume-123", false, ExpectedPrevious::Unbound) else {
        bail!("a broken automatic candidate must be refused");
    };
    ensure!(
        matches!(err, VolumeConfigError::Selection { .. }),
        "expected a discovery error, got {err:?}"
    );
    let after = read_config(&workspace)?;
    ensure!(before == after, "the failed file must be left untouched");

    let Err(load_err) =
        ScalewayConfig::load_from_iter_with_sources(["mriya"], loader_env, merge_env)
    else {
        bail!("the loader must reject the same broken file");
    };
    ensure!(
        load_err.to_string().contains("missing-parent.toml"),
        "loader error should name the missing parent: {load_err}"
    );
    Ok(())
}

/// The store still writes a UTF-8 selected file after the identity change.
#[test]
fn store_writes_a_utf8_selected_path() -> anyhow::Result<()> {
    let workspace = Workspace::new()?;
    workspace.write("mriya.toml", "default_volume_id = \"legacy\"\n")?;
    let selected = workspace.config.clone();
    let vars = [
        ("HOME", workspace.home.as_str()),
        ("XDG_CONFIG_HOME", workspace.home.as_str()),
        ("XDG_CONFIG_DIRS", workspace.home.as_str()),
        ("MRIYA_CONFIG_PATH", selected.as_str()),
    ];
    let (discovery_env, _merge) = shared_env(&vars, &workspace.root);
    let discovery = ConfigDiscovery::builder("mriya")
        .env_var("MRIYA_CONFIG_PATH")
        .config_file_name("mriya.toml")
        .dotfile_name(".mriya.toml")
        .project_file_name("mriya.toml")
        .env_source(discovery_env)
        .clear_project_roots()
        .add_project_root(&workspace.root)
        .build();
    let store = ConfigStore::with_discovery(discovery);

    let outcome = store.write_volume_id("volume-123", true, ExpectedPrevious::Unbound)?;

    ensure!(
        outcome.path() == &selected,
        "store should write the selected file: {outcome:?}"
    );
    Ok(())
}

/// A read-only lookup follows a symlinked selection outside its directory.
#[cfg(unix)]
#[rstest]
#[case::absolute(true)]
#[case::parent_relative(false)]
fn store_reads_a_legacy_id_through_a_symlink_outside_its_directory(
    #[case] use_absolute: bool,
) -> anyhow::Result<()> {
    let workspace = Workspace::new()?;
    let config_dir = workspace.root.join("config");
    let real = workspace.root.join("outside.toml");
    let config_dir_handle =
        cap_std::fs_utf8::Dir::open_ambient_dir(&workspace.root, ambient_authority())
            .context("open fixture root")?;
    config_dir_handle
        .create_dir_all("config")
        .context("create config directory")?;
    config_dir_handle
        .write(
            "outside.toml",
            "[scaleway]\ndefault_volume_id = \"linked-legacy\"\n",
        )
        .context("write real config")?;
    let link = config_dir.join("mriya.toml");
    let target = if use_absolute {
        real.clone()
    } else {
        camino::Utf8PathBuf::from("../outside.toml")
    };
    std::os::unix::fs::symlink(target.as_std_path(), link.as_std_path())
        .context("create symlinked config")?;
    let env: std::sync::Arc<MapEnv> = std::sync::Arc::new(
        MapEnv::new()
            .with_var("MRIYA_CONFIG_PATH", link.as_str())
            .with_current_dir(&workspace.root)
            .with_var("HOME", workspace.home.as_str()),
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
    let store = ConfigStore::with_discovery(discovery);

    let volume_id = store
        .current_volume_id()
        .context("read symlinked configuration")?;
    ensure!(
        volume_id.as_deref() == Some("linked-legacy"),
        "unexpected volume id: {volume_id:?}"
    );
    Ok(())
}
