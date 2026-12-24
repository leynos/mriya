//! Unit tests for required-selector validation in the configuration store.
//!
//! The store must refuse a failed required selector, a broken automatic
//! candidate with no loaded layer, a path that vanished after loading, and a
//! lossy rendering it cannot edit.

use anyhow::{Context as _, bail, ensure};
use camino::Utf8Path;
use cap_std::{ambient_authority, fs_utf8::Dir};
use rstest::rstest;
use tempfile::TempDir;

use super::{
    read::path_exists,
    test_support::{ConfigFixture, config_fixture, store_selecting},
    *,
};
use crate::{ConfigWriter, ExpectedPrevious};

/// A required selector that names a missing file surfaces the loader error.
#[rstest]
fn selected_path_reports_a_required_selector_error() -> anyhow::Result<()> {
    let tmp = TempDir::new().context("failed to create tempdir")?;
    let root = Utf8Path::from_path(tmp.path()).context("temp path should be UTF-8")?;
    let store = store_selecting(root, "missing.toml");

    let Err(ConfigStoreError::Selection { message }) = store.selected_path() else {
        bail!("a missing required selector must be refused");
    };
    ensure!(
        message.contains("missing.toml"),
        "error should name the selector: {message}"
    );
    ensure!(
        !path_exists(&root.join("missing.toml"))?,
        "the store must not create the missing file"
    );
    Ok(())
}

/// An automatic candidate that fails to load, with no loaded layer, is
/// refused rather than treated as absence.
#[rstest]
fn selected_path_reports_an_automatic_candidate_error(
    config_fixture: anyhow::Result<ConfigFixture>,
) -> anyhow::Result<()> {
    let ConfigFixture { _tmp, path, store } = config_fixture?;
    let directory = path.parent().context("fixture path should have a parent")?;
    let dir = Dir::open_ambient_dir(directory, ambient_authority())
        .context("fixture directory should open")?;
    dir.write(CONFIG_FILE_NAME, "extends = \"missing-parent.toml\"\n")
        .context("write the broken project file")?;

    let Err(ConfigStoreError::Selection { message }) = store.selected_path() else {
        bail!("a broken automatic candidate must be refused");
    };
    ensure!(
        message.contains("missing-parent.toml"),
        "error should name the missing parent: {message}"
    );
    Ok(())
}

/// A selected file that vanished after loading is reported as an I/O error.
#[rstest]
fn validate_selected_path_reports_a_vanished_file(
    config_fixture: anyhow::Result<ConfigFixture>,
) -> anyhow::Result<()> {
    let fixture = config_fixture?;
    fixture
        .store
        .write_volume_id("vol-123", true, ExpectedPrevious::Unbound)
        .context("seed the selected file")?;
    let directory = fixture
        .path
        .parent()
        .context("fixture path should have a parent")?;
    let name = fixture
        .path
        .file_name()
        .context("fixture path should name a file")?;
    let dir = Dir::open_ambient_dir(directory, ambient_authority())
        .context("fixture directory should open")?;
    dir.remove_file(name).context("remove the selected file")?;

    let Err(err) = fixture.store.validate_selected_path(&fixture.path) else {
        bail!("a vanished selected file must be refused");
    };
    let ConfigStoreError::Io { path, message } = err else {
        bail!("expected Io, got {err:?}");
    };
    ensure!(path == fixture.path, "error should cite the vanished path");
    ensure!(
        message.contains("disappeared after loading"),
        "error should explain the vanished file: {message}"
    );
    Ok(())
}

/// A UTF-8 selected candidate is not classified as a lossy rendering.
#[rstest]
fn utf8_candidate_is_not_lossy() -> anyhow::Result<()> {
    let tmp = TempDir::new().context("failed to create tempdir")?;
    let root = Utf8Path::from_path(tmp.path()).context("temp path should be UTF-8")?;
    let store = store_selecting(root, "mriya.toml");

    ensure!(
        !store.is_lossy_path(&root.join("mriya.toml")),
        "a UTF-8 candidate must not be lossy"
    );
    Ok(())
}
