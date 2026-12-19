//! macOS ACL detection contract, compiled and run only on a macOS host.
//!
//! macOS keeps native ACLs outside the POSIX mode. These cases use the real
//! `chmod(1)` ACL editor to grant or deny an ACL and assert that the writer
//! refuses a target carrying one, refuses an inheritable parent ACL through
//! the temporary file it creates, leaves the target untouched, binds the check
//! to opened objects, and still replaces an ACL-free owner-only file. The
//! module runs in CI's macOS job; the Linux suite cannot compile it.

use std::process::Command;

use camino::{Utf8Path, Utf8PathBuf};
use cap_std::{ambient_authority, fs::PermissionsExt as _, fs_utf8::Dir};

use super::{super::access::has_macos_acl, config_fixture};
use crate::{ConfigWriter, ExpectedPrevious};

/// Opens the directory containing `path` as a capability directory.
fn fixture_dir(path: &Utf8Path) -> Dir {
    let parent = path
        .parent()
        .expect("the fixture path should have a parent");
    Dir::open_ambient_dir(parent, ambient_authority()).expect("the parent should open")
}

/// Applies one access-control entry to `path` with the platform editor.
fn apply_acl(path: &Utf8Path, entry: &str) {
    let status = Command::new("/bin/chmod")
        .arg("+a")
        .arg(entry)
        .arg(path.as_str())
        .status()
        .expect("chmod should run");
    assert!(status.success(), "chmod +a {entry} should grant an ACL");
}

/// Opens `name` through the capability directory, as the writer does.
fn open_cap_file(dir: &Dir, name: &str) -> cap_std::fs_utf8::File {
    dir.open(name).expect("the target should open")
}

/// Confirms the writer's ACL check sees the granted entries.
fn assert_acl_present(dir: &Dir, name: &str, path: &Utf8Path) {
    let listing = Command::new("/bin/ls")
        .arg("-led")
        .arg(path.as_str())
        .output()
        .expect("ls should run");
    let shown = String::from_utf8_lossy(&listing.stdout);
    assert!(
        shown.contains("allow") || shown.contains("deny"),
        "ls -le should show the granted ACL: {shown}"
    );
    let file = open_cap_file(dir, name);
    assert!(
        has_macos_acl(&file, path).expect("the ACL should be readable"),
        "the writer's reader should see the granted ACL"
    );
}

/// Seeds `mriya.toml` in `dir` with owner-only permissions.
fn seed_private(dir: &Dir, contents: &str) {
    dir.write("mriya.toml", contents).expect("seed the target");
    dir.set_permissions("mriya.toml", cap_std::fs::Permissions::from_mode(0o600))
        .expect("the target should become owner-only");
}

/// Lists any temporary files left under `dir`.
fn leftovers(dir: &Dir) -> Vec<String> {
    dir.entries()
        .expect("the fixture directory should be readable")
        .filter_map(|entry| entry.ok())
        .filter_map(|entry| entry.file_name().ok())
        .filter(|name| name.starts_with(".mriya-toml-"))
        .collect()
}

/// The ACL check follows the opened object, not the path it came from.
///
/// An attacker may rename the checked path after the writer opens it. Binding
/// the check to the descriptor means the original object's entries are still
/// seen rather than an ACL-free replacement at the same path.
#[test]
fn the_acl_check_survives_a_path_swap() {
    let fixture = config_fixture().expect("fixture");
    let dir = fixture_dir(&fixture.path);
    seed_private(&dir, "default_volume_id = \"sentinel\"\n");
    apply_acl(&fixture.path, "everyone allow read");

    let opened = open_cap_file(&dir, "mriya.toml");
    dir.rename("mriya.toml", &dir, "moved.toml")
        .expect("the target should move");
    dir.write("mriya.toml", "replacement\n")
        .expect("the path should be reusable");
    dir.set_permissions("mriya.toml", cap_std::fs::Permissions::from_mode(0o600))
        .expect("the replacement should be owner-only");

    assert!(
        has_macos_acl(&opened, &fixture.path).expect("the opened object's ACL should be readable"),
        "the check must still see the opened object's ACL"
    );
    let replacement = open_cap_file(&dir, "mriya.toml");
    assert!(
        !has_macos_acl(&replacement, &fixture.path)
            .expect("the replacement ACL should be readable"),
        "the replacement should have no ACL"
    );
}

/// A target that cannot be opened is refused and left untouched.
#[test]
fn an_unopenable_target_is_refused_without_writing() {
    let fixture = config_fixture().expect("fixture");
    let dir = fixture_dir(&fixture.path);
    dir.remove_file("mriya.toml")
        .or_else(|error| {
            if error.kind() == std::io::ErrorKind::NotFound {
                Ok(())
            } else {
                Err(error)
            }
        })
        .expect("the existing target should be removed if present");
    dir.symlink("mriya.toml", "mriya.toml")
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
        dir.read_link("mriya.toml")
            .expect("the symlink should remain"),
        Utf8PathBuf::from("mriya.toml"),
        "a refused write must not replace the target"
    );
    let remaining = leftovers(&dir);
    assert!(
        remaining.is_empty(),
        "a refused write must not leave a temporary file: {remaining:?}"
    );
}

/// An existing ACL-free `0600` file can be replaced.
#[test]
fn an_acl_free_owner_only_target_is_replaced() {
    let fixture = config_fixture().expect("fixture");
    let dir = fixture_dir(&fixture.path);
    seed_private(&dir, "default_volume_id = \"sentinel\"\n");

    fixture
        .store
        .write_volume_id(
            "11111111-1111-1111-1111-111111111111",
            true,
            ExpectedPrevious::Unbound,
        )
        .expect("an ACL-free owner-only target should be writable");
    let replaced = dir.read_to_string("mriya.toml").expect("read the target");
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
    let dir = fixture_dir(&fixture.path);
    let sentinel = "default_volume_id = \"sentinel\"\n";
    dir.write("mriya.toml", sentinel).expect("seed the target");
    dir.set_permissions("mriya.toml", cap_std::fs::Permissions::from_mode(mode))
        .expect("the target should take the requested mode");
    assert_eq!(
        dir.metadata("mriya.toml")
            .expect("target metadata")
            .permissions()
            .mode()
            & 0o777,
        mode,
        "the target mode must not be the cause of the refusal"
    );
    apply_acl(&fixture.path, entry);
    assert_acl_present(&dir, "mriya.toml", &fixture.path);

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
        dir.read_to_string("mriya.toml").expect("read the target"),
        sentinel,
        "a refused write must not replace the target"
    );
}

/// An ACL-read failure after the target check refuses without writing.
///
/// The injected failure lands on the temporary file's ACL read, after the
/// target was accepted, so the cleanup path is the one under test. Nothing may
/// be published and no temporary file may remain.
#[test]
fn an_acl_read_failure_is_refused_without_writing() {
    let fixture = config_fixture().expect("fixture");
    let dir = fixture_dir(&fixture.path);
    let sentinel = "default_volume_id = \"sentinel\"\n";
    seed_private(&dir, sentinel);
    // The target's ACL read succeeds; the next one, for the temporary file,
    // fails.
    super::super::macos_acl::fail_after(1);

    let attempt = fixture.store.write_volume_id(
        "11111111-1111-1111-1111-111111111111",
        true,
        ExpectedPrevious::Unbound,
    );
    assert!(
        attempt.is_err(),
        "an ACL read failure must refuse the write"
    );
    assert_eq!(
        dir.read_to_string("mriya.toml").expect("read the target"),
        sentinel,
        "a refused write must not replace the target"
    );
    let remaining = leftovers(&dir);
    assert!(
        remaining.is_empty(),
        "a refused write must not leave a temporary file: {remaining:?}"
    );
}

/// An inheritable parent ACL is refused before a file is created.
#[test]
fn an_inheritable_parent_acl_is_refused_before_creating_the_target() {
    let fixture = config_fixture().expect("fixture");
    let dir = fixture_dir(&fixture.path);
    dir.remove_file("mriya.toml")
        .or_else(|error| {
            if error.kind() == std::io::ErrorKind::NotFound {
                Ok(())
            } else {
                Err(error)
            }
        })
        .expect("the existing target should be removed if present");
    let parent = fixture
        .path
        .parent()
        .expect("the fixture path should have a parent");
    apply_acl(parent, "everyone allow read,file_inherit,directory_inherit");
    let listed = Command::new("/bin/ls")
        .arg("-led")
        .arg(parent.as_str())
        .output()
        .expect("ls should run");
    let shown = String::from_utf8_lossy(&listed.stdout);
    assert!(
        shown.contains("allow") || shown.contains("deny"),
        "ls -le should show the inherited ACL on the parent: {shown}"
    );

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
        !dir.try_exists("mriya.toml")
            .expect("the target existence should be readable"),
        "a refused write must not create the target"
    );
}

/// Environment variable that turns the helper below into a child probe.
const BARE_RELATIVE_CHILD_ENV: &str = "MRIYA_MACOS_BARE_RELATIVE_CHILD";

/// Child probe that performs the bare relative write in its own process.
///
/// The parent spawns this test binary with the fixture as its working
/// directory and this variable set, so the process-wide current directory of
/// the main test process is never changed.
#[test]
fn bare_relative_config_child_probe() {
    if std::env::var_os(BARE_RELATIVE_CHILD_ENV).is_none() {
        return;
    }
    let relative = Utf8Path::new("mriya.toml");
    let document = super::super::read::parse_toml(
        relative,
        "default_volume_id = \"11111111-1111-1111-1111-111111111111\"\n",
    )
    .expect("the replacement document should parse");
    super::super::write::write_config(relative, &document)
        .expect("a bare relative path should complete a write");
}

/// A bare relative target name completes a full write on macOS.
///
/// `split_config_path` maps an empty parent to `.`, so the write reaches the
/// directory through ambient lookup, the ACL check sees the opened object, and
/// durability syncs that directory. The write runs in a child process with its
/// own working directory so parallel tests never observe a changed process
/// directory.
#[test]
fn a_bare_relative_config_name_completes_a_write() {
    let fixture = config_fixture().expect("fixture");
    let dir = fixture_dir(&fixture.path);
    seed_private(&dir, "default_volume_id = \"sentinel\"\n");
    let parent = fixture
        .path
        .parent()
        .expect("the fixture path should have a parent");

    let output = Command::new(std::env::current_exe().expect("the test binary path should read"))
        .arg("--nocapture")
        .arg("bare_relative_config_child_probe")
        .current_dir(parent.as_std_path())
        .env(BARE_RELATIVE_CHILD_ENV, "1")
        .output()
        .expect("the child test process should run");
    assert!(
        output.status.success(),
        "the child write failed\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );

    let replaced = dir.read_to_string("mriya.toml").expect("read the target");
    assert!(
        replaced.contains("11111111-1111-1111-1111-111111111111"),
        "the write should replace the target: {replaced}"
    );
    let remaining = leftovers(&dir);
    assert!(
        remaining.is_empty(),
        "a completed write must not leave a temporary file: {remaining:?}"
    );
}
