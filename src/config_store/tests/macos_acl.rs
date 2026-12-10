//! macOS ACL detection contract, compiled and run only on a macOS host.
//!
//! macOS keeps native ACLs outside the POSIX mode. These cases use the real
//! `chmod(1)` ACL editor to grant or deny an ACL and assert that the writer
//! refuses a target carrying one, refuses an inheritable parent ACL through
//! the temporary file it creates, leaves the target untouched, binds the check
//! to opened objects, and still replaces an ACL-free owner-only file. The
//! module runs in CI's macOS job; the Linux suite cannot compile it.

use std::{fs, os::unix::fs::PermissionsExt, process::Command};

use camino::Utf8Path;

use super::{super::access::has_macos_acl, config_fixture};
use crate::{ConfigWriter, ExpectedPrevious};

/// Applies one access-control entry to `path` with the platform editor.
fn apply_acl(path: &std::path::Path, entry: &str) {
    let status = Command::new("/bin/chmod")
        .arg("+a")
        .arg(entry)
        .arg(path)
        .status()
        .expect("chmod should run");
    assert!(status.success(), "chmod +a {entry} should grant an ACL");
}

/// Opens `path` through a capability directory, as the writer does.
fn open_cap_file(path: &std::path::Path) -> cap_std::fs_utf8::File {
    let parent = path.parent().expect("the path should have a parent");
    let name = path
        .file_name()
        .and_then(|name| name.to_str())
        .expect("the path should name a UTF-8 file");
    let parent = camino::Utf8Path::from_path(parent).expect("the parent should be UTF-8");
    let dir = cap_std::fs_utf8::Dir::open_ambient_dir(parent, cap_std::ambient_authority())
        .expect("the parent should open");
    dir.open(name).expect("the target should open")
}

/// Confirms the writer's ACL check sees the granted entries.
fn assert_acl_present(path: &std::path::Path) {
    let listing = Command::new("/bin/ls")
        .arg("-led")
        .arg(path)
        .output()
        .expect("ls should run");
    let shown = String::from_utf8_lossy(&listing.stdout);
    assert!(
        shown.contains("allow") || shown.contains("deny"),
        "ls -le should show the granted ACL: {shown}"
    );
    let file = open_cap_file(path);
    let utf8 = Utf8Path::from_path(path).expect("the fixture path should be UTF-8");
    assert!(
        has_macos_acl(&file, utf8).expect("the ACL should be readable"),
        "the writer's reader should see the granted ACL"
    );
}

/// The ACL check follows the opened object, not the path it came from.
///
/// An attacker may rename the checked path after the writer opens it. Binding
/// the check to the descriptor means the original object's entries are still
/// seen rather than an ACL-free replacement at the same path.
#[test]
fn the_acl_check_survives_a_path_swap() {
    let fixture = config_fixture().expect("fixture");
    let sentinel = "default_volume_id = \"sentinel\"\n";
    fs::write(&fixture.path, sentinel).expect("seed the target");
    fs::set_permissions(&fixture.path, fs::Permissions::from_mode(0o600))
        .expect("the target should become owner-only");
    apply_acl(fixture.path.as_std_path(), "everyone allow read");

    let opened = open_cap_file(fixture.path.as_std_path());
    let moved = fixture.path.with_extension("moved");
    fs::rename(&fixture.path, &moved).expect("the target should move");
    fs::write(&fixture.path, "replacement\n").expect("the path should be reusable");
    fs::set_permissions(&fixture.path, fs::Permissions::from_mode(0o600))
        .expect("the replacement should be owner-only");

    let label =
        Utf8Path::from_path(fixture.path.as_std_path()).expect("the fixture path should be UTF-8");
    // F_GETPATH may report a stale name after the rename, in which case the
    // identity check refuses. Either outcome is safe; reporting an ACL-free
    // object would not be.
    assert!(
        !matches!(has_macos_acl(&opened, label), Ok(false)),
        "the check must not report the moved object as ACL-free"
    );
    let replacement = open_cap_file(fixture.path.as_std_path());
    assert!(
        !has_macos_acl(&replacement, label).expect("the replacement ACL should be readable"),
        "the replacement should have no ACL"
    );
}

/// A target that cannot be opened is refused and left untouched.
#[test]
fn an_unopenable_target_is_refused_without_writing() {
    let fixture = config_fixture().expect("fixture");
    let _ = fs::remove_file(&fixture.path);
    let name = fixture
        .path
        .file_name()
        .expect("the fixture path should name a file");
    std::os::unix::fs::symlink(std::path::Path::new(name), &fixture.path)
        .expect("the self-symlink should be created");

    let attempt = fixture.store.write_volume_id(
        "11111111-1111-1111-1111-111111111111",
        true,
        ExpectedPrevious::Unbound,
    );
    assert!(
        attempt.is_err(),
        "an unopenable target must refuse the write"
    );
    assert_eq!(
        fs::read_link(&fixture.path).expect("the symlink should remain"),
        std::path::Path::new(name).to_path_buf(),
        "a refused write must not replace the target"
    );
    let leftovers: Vec<_> = fs::read_dir(
        fixture
            .path
            .parent()
            .expect("the fixture path should have a parent"),
    )
    .expect("the fixture directory should be readable")
    .filter_map(Result::ok)
    .map(|entry| entry.file_name().to_string_lossy().into_owned())
    .filter(|entry| entry.starts_with(".mriya-toml-"))
    .collect();
    assert!(
        leftovers.is_empty(),
        "a refused write must not leave a temporary file: {leftovers:?}"
    );
}

/// An existing ACL-free `0600` file can be replaced.
#[test]
fn an_acl_free_owner_only_target_is_replaced() {
    let fixture = config_fixture().expect("fixture");
    fs::write(&fixture.path, "default_volume_id = \"sentinel\"\n").expect("seed the target");
    fs::set_permissions(&fixture.path, fs::Permissions::from_mode(0o600))
        .expect("the target should become owner-only");

    fixture
        .store
        .write_volume_id(
            "11111111-1111-1111-1111-111111111111",
            true,
            ExpectedPrevious::Unbound,
        )
        .expect("an ACL-free owner-only target should be writable");
    let replaced = fs::read_to_string(&fixture.path).expect("read the target");
    assert!(
        replaced.contains("11111111-1111-1111-1111-111111111111"),
        "the write should replace the target: {replaced}"
    );
}

/// An existing target carrying an allow entry is refused and left untouched.
#[test]
fn a_target_allow_acl_is_refused_without_replacing_the_file() {
    assert_target_acl_is_refused("everyone allow read", 0o600);
}

/// An existing target carrying a deny entry is refused and left untouched.
#[test]
fn a_target_deny_acl_is_refused_without_replacing_the_file() {
    assert_target_acl_is_refused("everyone deny write", 0o600);
}

/// Grants `entry` on a `mode`-protected target and asserts the refusal.
fn assert_target_acl_is_refused(entry: &str, mode: u32) {
    let fixture = config_fixture().expect("fixture");
    let sentinel = "default_volume_id = \"sentinel\"\n";
    fs::write(&fixture.path, sentinel).expect("seed the target");
    fs::set_permissions(&fixture.path, fs::Permissions::from_mode(mode))
        .expect("the target should take the requested mode");
    assert_eq!(
        fs::metadata(&fixture.path)
            .expect("target metadata")
            .permissions()
            .mode()
            & 0o777,
        mode,
        "the target mode must not be the cause of the refusal"
    );
    apply_acl(fixture.path.as_std_path(), entry);
    assert_acl_present(fixture.path.as_std_path());

    let error = fixture
        .store
        .write_volume_id(
            "11111111-1111-1111-1111-111111111111",
            true,
            ExpectedPrevious::Unbound,
        )
        .expect_err("a target ACL must refuse the write");
    assert!(
        matches!(
            error,
            crate::VolumeConfigError::AccessControlUnsupported { .. }
        ),
        "expected the access-control refusal, got {error:?}"
    );
    assert_eq!(
        fs::read_to_string(&fixture.path).expect("read the target"),
        sentinel,
        "a refused write must not replace the target"
    );
}

/// An inheritable parent ACL is refused before a file is created.
#[test]
fn an_inheritable_parent_acl_is_refused_before_creating_the_target() {
    let fixture = config_fixture().expect("fixture");
    let _ = fs::remove_file(&fixture.path);
    let parent = fixture
        .path
        .parent()
        .expect("the fixture path should have a parent");
    apply_acl(
        parent.as_std_path(),
        "everyone allow read,file_inherit,directory_inherit",
    );
    assert_acl_present(parent.as_std_path());

    let error = fixture
        .store
        .write_volume_id(
            "11111111-1111-1111-1111-111111111111",
            true,
            ExpectedPrevious::Unbound,
        )
        .expect_err("a parent ACL must refuse the write");
    assert!(
        matches!(
            error,
            crate::VolumeConfigError::AccessControlUnsupported { .. }
        ),
        "expected the access-control refusal, got {error:?}"
    );
    assert!(
        !fixture.path.exists(),
        "a refused write must not create the target"
    );
}
