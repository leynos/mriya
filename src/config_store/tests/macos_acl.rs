//! macOS ACL detection contract, compiled and run only on a macOS host.
//!
//! macOS keeps native ACLs in the `com.apple.system.Security` extended
//! attribute. These cases use the real `chmod(1)` ACL editor to grant or deny
//! an ACL and assert that the writer refuses a parent directory or target that
//! carries one, leaves the target untouched, and still replaces an ACL-free
//! owner-only file. The module runs in CI's macOS job; the Linux suite cannot
//! compile it.

use std::{fs, os::unix::fs::PermissionsExt, process::Command};

use camino::Utf8Path;

use super::{
    super::{ConfigStoreError, ConfigWriter, access::has_macos_acl},
    config_fixture,
};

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

/// Confirms the platform's ACL attribute is visible to the writer's check.
fn assert_acl_present(path: &std::path::Path) {
    let file = fs::File::open(path).expect("the ACL target should open");
    let utf8 = Utf8Path::from_path(path).expect("the fixture path should be UTF-8");
    assert!(
        has_macos_acl(file, utf8).expect("the ACL attribute should be readable"),
        "the fixture should carry a native ACL"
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
        .write_volume_id("11111111-1111-1111-1111-111111111111", true, None)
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
        .write_volume_id("11111111-1111-1111-1111-111111111111", true, None)
        .expect_err("a target ACL must refuse the write");
    assert!(
        matches!(error, ConfigStoreError::AccessControlUnsupported { .. }),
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
        .write_volume_id("11111111-1111-1111-1111-111111111111", true, None)
        .expect_err("a parent ACL must refuse the write");
    assert!(
        matches!(error, ConfigStoreError::AccessControlUnsupported { .. }),
        "expected the access-control refusal, got {error:?}"
    );
    assert!(
        !fixture.path.exists(),
        "a refused write must not create the target"
    );
}

/// An unreadable target is refused rather than treated as ACL-free.
#[test]
fn an_unreadable_target_is_refused() {
    let fixture = config_fixture().expect("fixture");
    fs::write(&fixture.path, "default_volume_id = \"sentinel\"\n").expect("seed the target");
    fs::set_permissions(&fixture.path, fs::Permissions::from_mode(0o000))
        .expect("the target should become unreadable");

    let attempt = fixture
        .store
        .write_volume_id("11111111-1111-1111-1111-111111111111", true, None);
    let _ = fs::set_permissions(&fixture.path, fs::Permissions::from_mode(0o600));
    assert!(
        attempt.is_err(),
        "an unreadable access-control state must refuse the write"
    );
}
