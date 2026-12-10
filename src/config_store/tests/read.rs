//! Read-path tests for the configuration store.
//!
//! These cover parsing, missing parents, and reading the stored volume ID.

use anyhow::{Context as _, bail, ensure};
use rstest::rstest;

use super::{
    super::{
        read::{parse_toml, path_exists, read_config_following_links, split_config_path},
        *,
    },
    ConfigFixture,
    config_fixture,
};
use crate::{ConfigWriter, ExpectedPrevious};

/// A bare configuration filename is read and written relative to `.`.
///
/// The reader normalizes the empty parent to `.`; the writer uses the same
/// split, so an explicit relative candidate such as `mriya.toml` is addressed
/// consistently on every platform.
#[test]
fn a_bare_config_name_uses_the_current_directory() -> anyhow::Result<()> {
    let (parent, name) = split_config_path(camino::Utf8Path::new("mriya.toml"))?;
    ensure!(
        parent == camino::Utf8Path::new("."),
        "the parent should normalize to '.', got {parent}"
    );
    ensure!(name == "mriya.toml", "the file name should be preserved");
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

    let Err(err) = read_config_following_links(&missing_path) else {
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

// Kills the `current_volume_id` and `path_exists` survivors tracked in #55.
/// Confirms a persisted volume ID is read back exactly by the production store.
#[rstest]
fn current_volume_id_round_trips_written_id(
    config_fixture: anyhow::Result<ConfigFixture>,
) -> anyhow::Result<()> {
    let fixture = config_fixture?;
    fixture
        .store
        .write_volume_id("vol-123", false, ExpectedPrevious::Unbound)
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

/// `current_volume_id` only reads: a missing file stays absent and an existing
/// file keeps its bytes.
#[rstest]
fn current_volume_id_is_read_only(
    config_fixture: anyhow::Result<ConfigFixture>,
) -> anyhow::Result<()> {
    let fixture = config_fixture?;
    let directory = fixture
        .path
        .parent()
        .context("fixture path should have a parent")?;
    let dir = cap_std::fs_utf8::Dir::open_ambient_dir(directory, cap_std::ambient_authority())
        .context("fixture directory should open")?;
    let name = fixture
        .path
        .file_name()
        .context("fixture path should name a file")?;

    ensure!(!dir.exists(name), "the fixture should start without a file");
    let missing = fixture
        .store
        .current_volume_id()
        .context("read of a missing config should succeed")?;
    ensure!(
        missing.is_none(),
        "expected None without a config file, got {missing:?}"
    );
    ensure!(!dir.exists(name), "the query must not create the file");

    fixture
        .store
        .write_volume_id("vol-123", false, ExpectedPrevious::Unbound)
        .context("write volume id should succeed")?;
    let before = dir
        .read_to_string(name)
        .context("the written file should be readable")?;
    let stored = fixture
        .store
        .current_volume_id()
        .context("read volume id should succeed")?;
    ensure!(
        stored.as_deref() == Some("vol-123"),
        "expected the stored id, got {stored:?}"
    );
    let after = dir
        .read_to_string(name)
        .context("the file should still be readable")?;
    ensure!(before == after, "the query must not rewrite the file");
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
        .write_volume_id("vol-123", true, ExpectedPrevious::Unbound)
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
