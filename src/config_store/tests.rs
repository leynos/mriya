//! Tests for configuration store helpers.
//!
//! The configuration store handles discovery of `mriya.toml`, reads and parses
//! its content, and writes the `volume_id` entry used to mount cache volumes.
//! These tests cover creation and overwrite flows, plus error paths such as
//! invalid TOML and missing parent directories. Temporary directories and
//! fixtures keep each case isolated from repo configuration.

use anyhow::{Context as _, bail, ensure};
use rstest::{fixture, rstest};
use tempfile::TempDir;

use super::{
    read::{parse_toml, path_exists, read_config, read_volume_id},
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

fn discovery_for_path(path: &Utf8Path) -> anyhow::Result<ConfigDiscovery> {
    let root = path
        .parent()
        .context("temp path should have a parent directory")?;
    Ok(ConfigDiscovery::builder(APP_NAME)
        .env_var(CONFIG_ENV_VAR)
        .config_file_name(CONFIG_FILE_NAME)
        .dotfile_name(DOTFILE_NAME)
        .project_file_name(PROJECT_FILE_NAME)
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
    let ConfigFixture { path, store, .. } = config_fixture?;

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

#[rstest]
#[case("not = [")]
#[case("scaleway =")]
fn parse_toml_rejects_invalid_content(
    config_fixture: anyhow::Result<ConfigFixture>,
    #[case] contents: &str,
) -> anyhow::Result<()> {
    let fixture = config_fixture?;
    let Err(err) = parse_toml(&fixture.path, contents) else {
        bail!("parse should fail");
    };
    let ConfigStoreError::Parse { path, .. } = err else {
        bail!("expected parse error");
    };
    ensure!(path == fixture.path, "error should cite the config path");
    Ok(())
}

#[rstest]
fn read_config_reports_missing_parent_dir(
    config_fixture: anyhow::Result<ConfigFixture>,
) -> anyhow::Result<()> {
    let fixture = config_fixture?;
    let parent = fixture
        .path
        .parent()
        .context("config path should have a parent directory")?;
    let missing_path = parent.join("missing").join("nested").join("mriya.toml");

    let Err(err) = read_config(&missing_path) else {
        bail!("read should fail");
    };
    let ConfigStoreError::Io { path, .. } = err else {
        bail!("expected io error");
    };
    let missing_parent = missing_path
        .parent()
        .context("missing path should have a parent directory")?;
    ensure!(
        path == missing_parent.to_path_buf(),
        "error should cite the missing parent directory"
    );
    Ok(())
}

#[rstest]
fn read_volume_id_rejects_non_table_root(
    config_fixture: anyhow::Result<ConfigFixture>,
) -> anyhow::Result<()> {
    let fixture = config_fixture?;
    let Err(err) = read_volume_id(&fixture.path, &toml::Value::String("nope".into())) else {
        bail!("read should fail");
    };
    let ConfigStoreError::InvalidStructure { path, .. } = err else {
        bail!("expected invalid structure error");
    };
    ensure!(path == fixture.path, "error should cite the config path");
    Ok(())
}

// Kills the `current_volume_id` and `path_exists` survivors tracked in #55.
/// Confirms a persisted volume ID is read back exactly by the production store.
#[rstest]
fn current_volume_id_round_trips_written_id(
    config_fixture: anyhow::Result<ConfigFixture>,
) -> anyhow::Result<()> {
    let fixture = config_fixture?;
    fixture
        .store
        .write_volume_id("vol-123", false, None)
        .context("write volume id should succeed")?;

    let volume_id = fixture
        .store
        .current_volume_id()
        .context("read volume id should succeed")?;
    ensure!(
        volume_id.as_deref() == Some("vol-123"),
        "expected the exact written id, got {volume_id:?}"
    );
    Ok(())
}

/// Confirms a missing config remains a successful `None` result.
#[rstest]
fn current_volume_id_returns_none_when_config_missing(
    config_fixture: anyhow::Result<ConfigFixture>,
) -> anyhow::Result<()> {
    let fixture = config_fixture?;
    let volume_id = fixture
        .store
        .current_volume_id()
        .context("read of a missing config should succeed")?;
    ensure!(
        volume_id.is_none(),
        "expected None without a config file, got {volume_id:?}"
    );
    Ok(())
}

/// Checks that probing through a regular-file parent preserves the I/O error.
#[rstest]
fn path_exists_reports_non_directory_parent(
    config_fixture: anyhow::Result<ConfigFixture>,
) -> anyhow::Result<()> {
    let fixture = config_fixture?;
    // Seed a regular file, then probe a path that uses it as a parent
    // directory: opening it fails with NotADirectory, which must surface
    // as an Io error rather than being swallowed as "does not exist".
    fixture
        .store
        .write_volume_id("vol-123", true, None)
        .context("seed config should succeed")?;
    let nested = fixture.path.join("mriya.toml");

    let Err(err) = path_exists(&nested) else {
        bail!("probe through a file should fail");
    };
    let ConfigStoreError::Io { path, .. } = err else {
        bail!("expected io error, got {err:?}");
    };
    ensure!(
        path == fixture.path,
        "error should cite the non-directory parent"
    );
    Ok(())
}
