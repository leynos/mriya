//! Tests for configuration store helpers.
//!
//! The configuration store handles discovery of `mriya.toml`, reads and parses
//! its content, and writes the `volume_id` entry used to mount cache volumes.
//! These tests cover creation and overwrite flows, plus error paths such as
//! invalid TOML and missing parent directories. Temporary directories and
//! fixtures keep each case isolated from repo configuration.

use std::sync::Arc;

use anyhow::{Context as _, bail, ensure};
use ortho_config::MapEnv;
use rstest::{fixture, rstest};
use tempfile::TempDir;

use super::{
    read::{parse_toml, read_config},
    volume::read_volume_id,
    *,
};

struct ConfigFixture {
    _tmp: TempDir,
    path: Utf8PathBuf,
    store: ConfigStore,
}

#[fixture]
fn config_fixture() -> anyhow::Result<ConfigFixture> {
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
fn discovery_for_path(path: &Utf8Path) -> anyhow::Result<ConfigDiscovery> {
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

fn temp_config_path(tmp: &TempDir) -> anyhow::Result<Utf8PathBuf> {
    Utf8PathBuf::from_path_buf(tmp.path().join("mriya.toml"))
        .map_err(|path| anyhow::anyhow!("temp path should be utf8: {}", path.display()))
}

#[rstest]
fn write_volume_id_creates_config_file(
    config_fixture: anyhow::Result<ConfigFixture>,
) -> anyhow::Result<()> {
    // Bind the guard so the temporary directory outlives the writes below.
    let ConfigFixture { _tmp, path, store } = config_fixture?;

    let written_path = store
        .write_volume_id("vol-123", true, None)
        .context("write volume id should succeed")?;

    ensure!(written_path == path, "written path should match fixture");
    let contents = read_config(&path).context("read config should succeed")?;
    let value = parse_toml(&path, &contents).context("parse config should succeed")?;
    let volume_id = read_volume_id(&path, &value).context("extract volume id should succeed")?;
    ensure!(
        volume_id == Some(String::from("vol-123")),
        "volume id should round-trip"
    );
    Ok(())
}

/// Confirms the store writes the root-level key that `ortho_config` reads,
/// rather than the `[scaleway]` section earlier releases used.
#[rstest]
fn write_volume_id_uses_root_level_key(
    config_fixture: anyhow::Result<ConfigFixture>,
) -> anyhow::Result<()> {
    // Bind the guard so the temporary directory outlives the writes below.
    let ConfigFixture { _tmp, path, store } = config_fixture?;

    store
        .write_volume_id("vol-123", true, None)
        .context("write volume id should succeed")?;

    let contents = read_config(&path).context("read config should succeed")?;
    let value = parse_toml(&path, &contents).context("parse config should succeed")?;
    let table = value
        .as_table()
        .context("configuration root should be a table")?;
    ensure!(
        table.get(VOLUME_KEY).and_then(toml::Value::as_str) == Some("vol-123"),
        "volume id should be a root-level key"
    );
    ensure!(
        !table.contains_key(LEGACY_SCALEWAY_SECTION),
        "the store must not write the legacy section"
    );
    Ok(())
}

/// Builds a store whose discovery selects `name` inside `root`, with the
/// fixture root as the only working directory and XDG location.
fn store_selecting(root: &Utf8Path, name: &str) -> ConfigStore {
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

/// The loader parses only these extensions as something other than TOML, so a
/// store that refused more than this would reject a file `run` accepts.
#[rstest]
#[case::yaml("mriya.yaml", "default_volume_id: legacy\n", Some("yaml"))]
#[case::json5("mriya.json5", "{ default_volume_id: 'legacy' }\n", Some("json5"))]
#[case::named_toml("config.conf", "default_volume_id = \"legacy\"\n", None)]
#[case::extensionless("mriya-config", "default_volume_id = \"legacy\"\n", None)]
#[case::uppercase_yaml("MRIYA.YAML", "default_volume_id: legacy\n", Some("YAML"))]
#[case::mixed_case_json5("mriya.Json5", "{ default_volume_id: 'legacy' }\n", Some("Json5"))]
#[case::uppercase_conf("CONFIG.CONF", "default_volume_id = \"legacy\"\n", None)]
fn write_volume_id_matches_the_loader_format_classification(
    #[case] name: &str,
    #[case] contents: &str,
    #[case] refused_format: Option<&str>,
) -> anyhow::Result<()> {
    let tmp = TempDir::new().context("failed to create tempdir")?;
    let root = Utf8Path::from_path(tmp.path()).context("temp path should be UTF-8")?;
    Dir::open_ambient_dir(root, ambient_authority())
        .context("temp directory should open")?
        .write(name, contents)
        .with_context(|| format!("write {name}"))?;
    let store = store_selecting(root, name);

    let result = store.write_volume_id("vol-123", true, None);

    if let Some(expected) = refused_format {
        let Err(err) = result else {
            bail!("{name} must not be edited as TOML");
        };
        let ConfigStoreError::UnsupportedFormat { path, format } = err else {
            bail!("expected UnsupportedFormat, got {err:?}");
        };
        ensure!(path == root.join(name), "error should cite {name}");
        ensure!(
            format == expected,
            "error should name {expected}, got {format}"
        );
    } else {
        let written = result.with_context(|| format!("{name} is TOML and should be edited"))?;
        ensure!(written == root.join(name), "store should write {name}");
    }
    Ok(())
}

#[rstest]
fn write_volume_id_rejects_existing_without_force(
    config_fixture: anyhow::Result<ConfigFixture>,
) -> anyhow::Result<()> {
    let fixture = config_fixture?;
    fixture
        .store
        .write_volume_id("vol-123", true, None)
        .context("seed config should succeed")?;

    let Err(err) = fixture.store.write_volume_id("vol-456", false, None) else {
        bail!("overwrite should fail without force");
    };

    let ConfigStoreError::VolumeAlreadyConfigured { volume_id } = err else {
        bail!("expected VolumeAlreadyConfigured error");
    };
    ensure!(volume_id == "vol-123", "error should report existing id");
    Ok(())
}

#[rstest]
fn write_volume_id_overwrites_when_forced(
    config_fixture: anyhow::Result<ConfigFixture>,
) -> anyhow::Result<()> {
    let fixture = config_fixture?;
    fixture
        .store
        .write_volume_id("vol-123", true, None)
        .context("seed config should succeed")?;

    fixture
        .store
        .write_volume_id("vol-456", true, None)
        .context("overwrite config should succeed")?;

    let contents = read_config(&fixture.path).context("read config should succeed")?;
    let value = parse_toml(&fixture.path, &contents).context("parse config should succeed")?;
    let volume_id =
        read_volume_id(&fixture.path, &value).context("extract volume id should succeed")?;
    ensure!(
        volume_id == Some(String::from("vol-456")),
        "forced overwrite should replace the volume id"
    );
    Ok(())
}

#[rstest]
fn a_forced_write_refuses_a_value_that_changed_after_the_check(
    config_fixture: anyhow::Result<ConfigFixture>,
) -> anyhow::Result<()> {
    let fixture = config_fixture?;
    // Another writer publishes a different volume after the legacy check.
    fixture
        .store
        .write_volume_id("vol-other", true, None)
        .context("seed the changed volume")?;

    let Err(err) = fixture
        .store
        .write_volume_id("vol-new", true, Some(Some("vol-checked")))
    else {
        bail!("a changed file must not be replaced");
    };
    let ConfigStoreError::VolumeChangedSinceCheck { expected, .. } = err else {
        bail!("expected a change conflict, got {err:?}");
    };
    ensure!(
        expected.as_deref() == Some("vol-checked"),
        "unexpected expected value {expected:?}"
    );
    let current = fixture
        .store
        .current_volume_id()
        .context("read volume id")?;
    ensure!(
        current.as_deref() == Some("vol-other"),
        "current {current:?}"
    );
    Ok(())
}

#[rstest]
fn a_forced_write_accepts_the_value_that_was_checked(
    config_fixture: anyhow::Result<ConfigFixture>,
) -> anyhow::Result<()> {
    let fixture = config_fixture?;
    fixture
        .store
        .write_volume_id("vol-checked", true, None)
        .context("seed the checked volume")?;
    fixture
        .store
        .write_volume_id("vol-new", true, Some(Some("vol-checked")))
        .context("an unchanged value may be replaced")?;
    let current = fixture
        .store
        .current_volume_id()
        .context("read volume id")?;
    ensure!(current.as_deref() == Some("vol-new"), "current {current:?}");
    Ok(())
}

/// A write bound to an absent file refuses a value that appeared meanwhile.
#[rstest]
fn a_forced_write_refuses_a_value_that_appeared_after_an_absent_check(
    config_fixture: anyhow::Result<ConfigFixture>,
) -> anyhow::Result<()> {
    let fixture = config_fixture?;
    fixture
        .store
        .write_volume_id("vol-new", true, None)
        .context("seed a value after the absent check")?;

    let Err(err) = fixture.store.write_volume_id("vol-other", true, Some(None)) else {
        bail!("a value that appeared must not be replaced");
    };
    ensure!(
        matches!(
            err,
            ConfigStoreError::VolumeChangedSinceCheck {
                expected: None,
                actual: Some(_),
                ..
            }
        ),
        "{err:?}"
    );
    Ok(())
}

/// A write bound to an absent file proceeds while the file stays absent.
#[rstest]
fn a_forced_write_accepts_an_absent_file_that_is_still_absent(
    config_fixture: anyhow::Result<ConfigFixture>,
) -> anyhow::Result<()> {
    let fixture = config_fixture?;
    fixture
        .store
        .write_volume_id("vol-new", true, Some(None))
        .context("an absent file may be created")?;
    Ok(())
}

/// A symlinked target is refused and its referent is left untouched.
#[cfg(unix)]
#[rstest]
fn a_symlinked_target_is_refused() -> anyhow::Result<()> {
    use cap_std::{ambient_authority, fs_utf8::Dir};

    use super::access::{Names, refuse_symlink};

    let tmp = TempDir::new().context("tempdir")?;
    let root = Utf8PathBuf::from_path_buf(tmp.path().to_path_buf())
        .map_err(|path| anyhow::anyhow!("non-UTF-8 path: {}", path.display()))?;
    Dir::open_ambient_dir(&root, ambient_authority())?.write("referent.toml", "kept\n")?;
    std::os::unix::fs::symlink("referent.toml", root.join("mriya.toml").as_std_path())?;
    let dir = Dir::open_ambient_dir(&root, ambient_authority())?;
    let names = Names {
        target: "mriya.toml",
        replacement: "replacement.tmp",
    };

    let Err(err) = refuse_symlink(&dir, &names, &root.join("mriya.toml")) else {
        bail!("a symlinked target must be refused");
    };
    let ConfigStoreError::Symlinked { path } = err else {
        bail!("expected a symlink refusal, got {err:?}");
    };
    ensure!(path == root.join("mriya.toml"), "unexpected path {path}");
    Ok(())
}

#[cfg(target_os = "macos")]
mod macos_acl;
mod read;
