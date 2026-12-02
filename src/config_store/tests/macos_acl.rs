//! macOS ACL detection contract, compiled and run only on a macOS host.
//!
//! macOS keeps native ACLs in the `com.apple.system.Security` extended
//! attribute. These cases use the real `chmod(1)` ACL editor to grant an ACL
//! and assert that the writer refuses a parent directory or target that
//! carries one, leaves the target untouched, and still writes when neither
//! carries one. The contract cannot run on Linux, so a macOS host must execute
//! this module for the security path to be considered verified.

use std::{fs, process::Command};

use super::{
    super::{ConfigStoreError, ConfigWriter},
    config_fixture,
};

/// Grants `everyone` read access through the platform ACL editor.
fn apply_acl(path: &std::path::Path) {
    let status = Command::new("/bin/chmod")
        .arg("+a")
        .arg("everyone allow read")
        .arg(path)
        .status()
        .expect("chmod should run");
    assert!(status.success(), "chmod +a should grant an ACL");
}

/// An ACL-free target can be replaced.
#[test]
fn an_acl_free_target_is_written() {
    let fixture = config_fixture().expect("fixture");
    let _ = fs::remove_file(&fixture.path);
    fixture
        .store
        .write_volume_id("11111111-1111-1111-1111-111111111111", true, None)
        .expect("an ACL-free target should be writable");
    assert!(fixture.path.exists(), "the write should create the target");
}

/// An existing target carrying an ACL is refused and left untouched.
#[test]
fn a_target_acl_is_refused_without_replacing_the_file() {
    let fixture = config_fixture().expect("fixture");
    let sentinel = "default_volume_id = \"sentinel\"\n";
    fs::write(&fixture.path, sentinel).expect("seed the target");
    apply_acl(fixture.path.as_std_path());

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

/// A parent directory carrying an ACL is refused before a file is created.
#[test]
fn a_parent_acl_is_refused_before_creating_the_target() {
    let fixture = config_fixture().expect("fixture");
    let _ = fs::remove_file(&fixture.path);
    let parent = fixture
        .path
        .parent()
        .expect("the fixture path should have a parent");
    apply_acl(parent.as_std_path());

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
