//! Linux POSIX ACL tests for configuration replacement.
//!
//! The writer creates a private replacement and copies the target's access ACL
//! onto it before the rename. These tests run on a real filesystem so the
//! kernel validates the ACL transfer and inheritance rules rather than a mock.

use anyhow::{Context as _, ensure};
use camino::Utf8Path;
use cap_std::{ambient_authority, fs_utf8::Dir};
use rustix::{
    fs::{XattrFlags, getxattr, setxattr},
    io::Errno,
};

use super::{ConfigFixture, config_fixture};
use crate::{
    ConfigWriter,
    ExpectedPrevious,
    VolumeConfigError,
    config_store::acl::fail_next_acl_copy,
};

/// Access ACL extended attribute name.
const ACCESS_ACL: &str = "system.posix_acl_access";
/// Default ACL extended attribute name on a directory.
const DEFAULT_ACL: &str = "system.posix_acl_default";

/// Builds a valid POSIX ACL with one named-user entry and a mask.
fn named_user_acl() -> Vec<u8> {
    const ACL_USER_OBJ: u16 = 0x01;
    const ACL_USER: u16 = 0x02;
    const ACL_GROUP_OBJ: u16 = 0x04;
    const ACL_MASK: u16 = 0x10;
    const ACL_OTHER: u16 = 0x20;
    const UNDEFINED_ID: u32 = u32::MAX;
    let entries: [(u16, u16, u32); 5] = [
        (ACL_USER_OBJ, 0o6, UNDEFINED_ID),
        (ACL_USER, 0o4, 65_534),
        (ACL_GROUP_OBJ, 0o0, UNDEFINED_ID),
        (ACL_MASK, 0o4, UNDEFINED_ID),
        (ACL_OTHER, 0o0, UNDEFINED_ID),
    ];
    let mut acl = Vec::with_capacity(4 + entries.len() * 8);
    acl.extend_from_slice(&2_u32.to_ne_bytes());
    for (tag, perm, id) in entries {
        acl.extend_from_slice(&tag.to_ne_bytes());
        acl.extend_from_slice(&perm.to_ne_bytes());
        acl.extend_from_slice(&id.to_ne_bytes());
    }
    acl
}

/// Sets an extended attribute on `path`.
fn set_acl(path: &Utf8Path, name: &str, value: &[u8]) -> anyhow::Result<()> {
    setxattr(path.as_std_path(), name, value, XattrFlags::empty())
        .with_context(|| format!("set {name} on {path}"))
}

/// Reads the access ACL on `path`, or `None` when the file has none.
fn read_access_acl(path: &Utf8Path) -> anyhow::Result<Option<Vec<u8>>> {
    let mut buffer = vec![0_u8; 4096];
    match getxattr(path.as_std_path(), ACCESS_ACL, &mut buffer) {
        Ok(size) => {
            buffer.truncate(size);
            Ok(Some(buffer))
        }
        Err(Errno::NODATA | Errno::NOTSUP) => Ok(None),
        Err(error) => Err(error).with_context(|| format!("read {ACCESS_ACL} from {path}")),
    }
}

/// Returns temporary replacement files left in `dir`.
fn leftovers(dir: &Dir) -> Vec<String> {
    dir.entries()
        .expect("the fixture directory should be readable")
        .filter_map(|entry| entry.ok())
        .filter_map(|entry| entry.file_name().ok())
        .filter(|name| name.starts_with(".mriya-toml-"))
        .collect()
}

/// Reads the fixture configuration file as text.
fn read_fixture(path: &Utf8Path) -> anyhow::Result<String> {
    let parent = path.parent().context("fixture path should have a parent")?;
    let name = path
        .file_name()
        .context("fixture path should name a file")?;
    Dir::open_ambient_dir(parent, ambient_authority())
        .context("open fixture directory")?
        .read_to_string(name)
        .context("read fixture file")
}

/// A named-user access ACL on an existing target is copied to the replacement.
#[test]
fn an_existing_target_acl_survives_replacement() -> anyhow::Result<()> {
    let ConfigFixture { _tmp, path, store } = config_fixture()?;
    store
        .write_volume_id("vol-old", true, ExpectedPrevious::Unbound)
        .context("seed the target")?;
    let acl = named_user_acl();
    set_acl(&path, ACCESS_ACL, &acl)?;
    let before = read_access_acl(&path)?.context("target should carry the seeded ACL")?;

    store
        .write_volume_id("vol-new", true, ExpectedPrevious::Unbound)
        .context("replace the target")?;
    let after = read_access_acl(&path)?.context("replacement should keep the target ACL")?;

    ensure!(
        after == before,
        "the replacement must preserve the exact target ACL: before={before:?} after={after:?}"
    );
    Ok(())
}

/// A replacement in a directory with a default ACL keeps no inherited entries
/// when the target itself has no access ACL.
#[test]
fn a_default_directory_acl_is_not_left_on_the_replacement() -> anyhow::Result<()> {
    let ConfigFixture { _tmp, path, store } = config_fixture()?;
    store
        .write_volume_id("vol-old", true, ExpectedPrevious::Unbound)
        .context("seed the target without an ACL")?;
    let root = path.parent().context("fixture path should have a parent")?;
    let dir = Dir::open_ambient_dir(root, ambient_authority()).context("open fixture directory")?;
    set_acl(root, DEFAULT_ACL, &named_user_acl())?;
    // Prove the default ACL really is inherited by a new file in this dir.
    dir.write("probe", "probe")?;
    ensure!(
        read_access_acl(&root.join("probe"))?.is_some(),
        "the fixture default ACL should be inherited by a new file"
    );
    dir.remove_file("probe")?;
    ensure!(
        read_access_acl(&path)?.is_none(),
        "the target should still have no access ACL"
    );

    store
        .write_volume_id("vol-new", true, ExpectedPrevious::Unbound)
        .context("replace the target")?;
    ensure!(
        read_access_acl(&path)?.is_none(),
        "inherited default-ACL entries must not survive when the target has none"
    );
    Ok(())
}

/// A failed ACL copy removes the replacement, reports the failure, and leaves
/// the previous configuration intact.
#[test]
fn an_acl_copy_failure_leaves_no_replacement_file() -> anyhow::Result<()> {
    let ConfigFixture { _tmp, path, store } = config_fixture()?;
    store
        .write_volume_id("vol-old", true, ExpectedPrevious::Unbound)
        .context("seed the target")?;
    let before = read_fixture(&path)?;

    fail_next_acl_copy();
    let error = store
        .write_volume_id("vol-new", true, ExpectedPrevious::Unbound)
        .expect_err("the injected ACL failure must fail the write");
    ensure!(
        matches!(error, VolumeConfigError::Access { .. }),
        "expected an access error, got {error:?}"
    );
    ensure!(
        read_fixture(&path)? == before,
        "a failed replacement must leave the previous configuration intact"
    );
    let root = path.parent().context("fixture path should have a parent")?;
    let dir = Dir::open_ambient_dir(root, ambient_authority()).context("open fixture directory")?;
    ensure!(
        leftovers(&dir).is_empty(),
        "no temporary replacement may remain: {:?}",
        leftovers(&dir)
    );
    Ok(())
}
