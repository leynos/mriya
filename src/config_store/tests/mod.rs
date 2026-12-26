//! Tests for configuration store helpers.
//!
//! The configuration store handles discovery of `mriya.toml`, reads and parses
//! its content, and writes the `volume_id` entry used to mount cache volumes.
//! These tests cover creation and overwrite flows, plus error paths such as
//! invalid TOML and missing parent directories. Temporary directories and
//! fixtures keep each case isolated from repo configuration.

use anyhow::{Context as _, bail, ensure};
use camino::Utf8Path;
use cap_std::{ambient_authority, fs_utf8::Dir};
use rstest::rstest;
use tempfile::TempDir;

use super::{
    read::{parse_toml, read_config_following_links},
    test_support::{ConfigFixture, config_fixture, store_selecting},
    volume::read_volume_id,
    *,
};
use crate::{ConfigWriter, ExpectedPrevious, VolumeConfigError, VolumeConfigOutcome};

#[rstest]
fn write_volume_id_creates_config_file(
    config_fixture: anyhow::Result<ConfigFixture>,
) -> anyhow::Result<()> {
    // Bind the guard so the temporary directory outlives the writes below.
    let ConfigFixture { _tmp, path, store } = config_fixture?;

    let outcome = store
        .write_volume_id("vol-123", true, ExpectedPrevious::Unbound)
        .context("write volume id should succeed")?;

    #[cfg(unix)]
    ensure!(
        matches!(&outcome, VolumeConfigOutcome::Published(written) if written == &path),
        "written path should match fixture: {outcome:?}"
    );
    #[cfg(not(unix))]
    ensure!(
        matches!(&outcome, VolumeConfigOutcome::Unconfirmed(written) if written == &path),
        "a write without confirmed durability must remain unconfirmed: {outcome:?}"
    );
    let contents = read_config_following_links(&path).context("read config should succeed")?;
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
        .write_volume_id("vol-123", true, ExpectedPrevious::Unbound)
        .context("write volume id should succeed")?;

    let contents = read_config_following_links(&path).context("read config should succeed")?;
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

    let result = store.write_volume_id("vol-123", true, ExpectedPrevious::Unbound);

    if let Some(expected) = refused_format {
        let Err(err) = result else {
            bail!("{name} must not be edited as TOML");
        };
        let VolumeConfigError::UnsupportedFormat { path, format } = err else {
            bail!("expected UnsupportedFormat, got {err:?}");
        };
        ensure!(path == root.join(name), "error should cite {name}");
        ensure!(
            format == expected,
            "error should name {expected}, got {format}"
        );
    } else {
        let outcome = result.with_context(|| format!("{name} is TOML and should be edited"))?;
        ensure!(
            outcome.path() == &root.join(name),
            "store should write {name}: {outcome:?}"
        );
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
        .write_volume_id("vol-123", true, ExpectedPrevious::Unbound)
        .context("seed config should succeed")?;

    let Err(err) = fixture
        .store
        .write_volume_id("vol-456", false, ExpectedPrevious::Unbound)
    else {
        bail!("overwrite should fail without force");
    };

    let VolumeConfigError::AlreadyConfigured { volume_id } = err else {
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
        .write_volume_id("vol-123", true, ExpectedPrevious::Unbound)
        .context("seed config should succeed")?;

    fixture
        .store
        .write_volume_id("vol-456", true, ExpectedPrevious::Unbound)
        .context("overwrite config should succeed")?;

    let contents =
        read_config_following_links(&fixture.path).context("read config should succeed")?;
    let value = parse_toml(&fixture.path, &contents).context("parse config should succeed")?;
    let volume_id =
        read_volume_id(&fixture.path, &value).context("extract volume id should succeed")?;
    ensure!(
        volume_id == Some(String::from("vol-456")),
        "forced overwrite should replace the volume id"
    );
    Ok(())
}

#[cfg(unix)]
#[rstest]
fn a_forced_write_refuses_a_value_that_changed_after_the_check(
    config_fixture: anyhow::Result<ConfigFixture>,
) -> anyhow::Result<()> {
    let fixture = config_fixture?;
    // Another writer publishes a different volume after the legacy check.
    fixture
        .store
        .write_volume_id("vol-other", true, ExpectedPrevious::Unbound)
        .context("seed the changed volume")?;

    let Err(err) =
        fixture
            .store
            .write_volume_id("vol-new", true, ExpectedPrevious::Configured("vol-checked"))
    else {
        bail!("a changed file must not be replaced");
    };
    let VolumeConfigError::ChangedSinceCheck { expected, .. } = err else {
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

#[cfg(unix)]
#[rstest]
fn a_forced_write_accepts_the_value_that_was_checked(
    config_fixture: anyhow::Result<ConfigFixture>,
) -> anyhow::Result<()> {
    let fixture = config_fixture?;
    fixture
        .store
        .write_volume_id("vol-checked", true, ExpectedPrevious::Unbound)
        .context("seed the checked volume")?;
    fixture
        .store
        .write_volume_id("vol-new", true, ExpectedPrevious::Configured("vol-checked"))
        .context("an unchanged value may be replaced")?;
    let current = fixture
        .store
        .current_volume_id()
        .context("read volume id")?;
    ensure!(current.as_deref() == Some("vol-new"), "current {current:?}");
    Ok(())
}

/// A write bound to an absent file refuses a value that appeared meanwhile.
#[cfg(unix)]
#[rstest]
fn a_forced_write_refuses_a_value_that_appeared_after_an_absent_check(
    config_fixture: anyhow::Result<ConfigFixture>,
) -> anyhow::Result<()> {
    let fixture = config_fixture?;
    fixture
        .store
        .write_volume_id("vol-new", true, ExpectedPrevious::Unbound)
        .context("seed a value after the absent check")?;

    let Err(err) = fixture
        .store
        .write_volume_id("vol-other", true, ExpectedPrevious::Absent)
    else {
        bail!("a value that appeared must not be replaced");
    };
    ensure!(
        matches!(
            err,
            VolumeConfigError::ChangedSinceCheck {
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
#[cfg(unix)]
#[rstest]
fn a_forced_write_accepts_an_absent_file_that_is_still_absent(
    config_fixture: anyhow::Result<ConfigFixture>,
) -> anyhow::Result<()> {
    let fixture = config_fixture?;
    fixture
        .store
        .write_volume_id("vol-new", true, ExpectedPrevious::Absent)
        .context("an absent file may be created")?;
    Ok(())
}

/// On a platform without the advisory lock, a bound write is refused and the
/// file is left unchanged.
///
/// The forced replacement publishes only under the lock, so accepting a bound
/// write elsewhere would allocate a volume and then fail the final update.
#[cfg(not(unix))]
#[rstest]
fn a_bound_write_is_refused_without_changing_the_file(
    config_fixture: anyhow::Result<ConfigFixture>,
) -> anyhow::Result<()> {
    let fixture = config_fixture?;
    fixture
        .store
        .write_volume_id("vol-checked", true, ExpectedPrevious::Unbound)
        .context("seed the checked volume")?;

    let Err(err) =
        fixture
            .store
            .write_volume_id("vol-new", true, ExpectedPrevious::Configured("vol-checked"))
    else {
        bail!("an unsupported bound write must be refused");
    };
    ensure!(
        matches!(err, VolumeConfigError::ForcedReplacementUnsupported { .. }),
        "unexpected error: {err:?}"
    );
    let current = fixture
        .store
        .current_volume_id()
        .context("read volume id")?;
    ensure!(
        current.as_deref() == Some("vol-checked"),
        "the file must be unchanged, got {current:?}"
    );
    Ok(())
}

/// A symlinked target is refused and its referent is left untouched.
#[cfg(unix)]
#[rstest]
fn a_symlinked_target_is_refused() -> anyhow::Result<()> {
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

#[cfg(target_os = "linux")]
mod linux_acl;
#[cfg(target_os = "macos")]
mod macos_acl;
mod read;
