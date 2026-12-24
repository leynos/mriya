//! Tests for the cache directory-creation command and rsync cache protection.

use camino::Utf8Path;
use rstest::rstest;

use super::{super::*, fixtures::base_config};

// Tests for create_cache_directories_command

/// The managed subdirectories the command must create and give to the user.
///
/// This list is independent of `CACHE_SUBDIRECTORIES`: if a managed path is
/// dropped from the constant, the directory disappears but its export remains,
/// so the test must still fail.
const EXPECTED_SUBDIRECTORIES: [&str; 9] = [
    "cargo",
    "rustup",
    "target",
    "go/pkg/mod",
    "go/build-cache",
    "pip/cache",
    "npm/cache",
    "yarn/cache",
    "pnpm/store",
];

#[rstest]
fn create_cache_directories_command_includes_all_subdirectories(base_config: SyncConfig) {
    let cmd = create_cache_directories_command("/mriya", "ubuntu");

    let operands_section = cmd
        .split_once("sudo mkdir -p ")
        .and_then(|(_, tail)| tail.split_once(" && sudo chown "))
        .map(|(operands, _)| operands)
        .expect("the command should create directories and then give them to the owner");
    let operands: std::collections::BTreeSet<&str> = operands_section.split_whitespace().collect();
    let expected: std::collections::BTreeSet<String> = EXPECTED_SUBDIRECTORIES
        .iter()
        .map(|subdir| format!("/mriya/{subdir}"))
        .collect();
    let expected_refs: std::collections::BTreeSet<&str> =
        expected.iter().map(String::as_str).collect();
    assert_eq!(operands, expected_refs, "directory operands differ: {cmd}");

    // Every exported cache path from the routing preamble must also have a
    // matching directory operand, so a removal from either list is caught.
    let exports = super::super::remote_command::cache_exports(&base_config);
    let exported_paths: std::collections::BTreeSet<&str> = exports
        .split("; ")
        .filter_map(|statement| statement.trim().strip_prefix("export "))
        .filter_map(|assignment| assignment.split_once('='))
        .map(|(_, value)| value)
        .collect();
    assert_eq!(
        exported_paths, expected_refs,
        "every exported cache path must have a directory operand"
    );

    // Verify it uses sudo mkdir -p for idempotency (sudo required because
    // the mount point is root-owned after mounting)
    assert!(
        cmd.contains("sudo mkdir -p "),
        "expected sudo mkdir -p, got: {cmd}"
    );

    // Verify the directories are handed to the SSH user and that a failure
    // is not masked.
    assert!(
        cmd.contains("&& sudo chown ubuntu "),
        "expected the directories to be given to the SSH user, got: {cmd}"
    );
    assert!(
        !cmd.contains("|| true"),
        "a failed directory creation must not be masked, got: {cmd}"
    );
}

/// A symlink at an intermediate cache directory must be refused before any
/// `mkdir` or `chown` can follow it.
#[test]
fn create_cache_directories_command_checks_intermediate_components() {
    let cmd = create_cache_directories_command("/mriya", "ubuntu");
    let mkdir = cmd
        .find("sudo mkdir -p ")
        .expect("the command should create directories");

    for subdir in EXPECTED_SUBDIRECTORIES {
        let mut current = String::from("/mriya");
        for component in subdir.split('/') {
            current.push('/');
            current.push_str(component);
            let check = format!("if [ -L {current} ]");
            let position = cmd.find(&check).unwrap_or_else(|| {
                panic!("missing symlink check for '{current}' in command: {cmd}")
            });
            assert!(
                position < mkdir,
                "the symlink check for '{current}' must run before mkdir: {cmd}"
            );
        }
    }
}

/// A symlink at an intermediate cache directory such as `<mount>/go` is
/// refused by the shell before `sudo mkdir` or `sudo chown` can follow it.
#[cfg(unix)]
#[rstest]
#[case::symlinked_intermediate(true, false)]
#[case::ordinary(false, true)]
fn create_cache_directories_refuses_intermediate_symlinks(
    #[case] should_symlink: bool,
    #[case] should_create: bool,
) {
    use cap_std::{ambient_authority, fs::PermissionsExt as _, fs_utf8::Dir};

    let temporary = tempfile::TempDir::new().expect("temporary directory");
    let root = camino::Utf8Path::from_path(temporary.path()).expect("UTF-8 temporary path");
    let mount = root.join("mnt");
    let dir = Dir::open_ambient_dir(root, ambient_authority()).expect("open fixture root");
    dir.create_dir_all("mnt").expect("mount fixture");
    dir.create_dir_all("outside").expect("outside fixture");
    dir.create_dir_all("bin").expect("fake bin fixture");
    if should_symlink {
        dir.symlink_contents(root.join("outside"), "mnt/go")
            .expect("intermediate symlink");
    }
    let log = root.join("sudo.log");
    dir.write(
        "bin/sudo",
        "#!/bin/sh\nprintf 'sudo %s\\n' \"$*\" >> \"$MRIYA_TEST_SUDO_LOG\"\n",
    )
    .expect("write fake sudo");
    dir.set_permissions("bin/sudo", cap_std::fs::Permissions::from_mode(0o755))
        .expect("fake sudo executable");

    let command = create_cache_directories_command(mount.as_str(), "ubuntu");
    let output = std::process::Command::new("/bin/sh")
        .arg("-c")
        .arg(&command)
        .env("PATH", format!("{root}/bin:/usr/bin:/bin"))
        .env("MRIYA_TEST_SUDO_LOG", &log)
        .output()
        .expect("run cache directory command");

    if should_symlink {
        assert!(
            !output.status.success(),
            "a symlinked intermediate must fail: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(
            String::from_utf8_lossy(&output.stderr).contains("is a symlink"),
            "the refusal should name the symlink: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let logged = match dir.read_to_string("sudo.log") {
            Ok(contents) => contents,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => String::new(),
            Err(error) => panic!("read fake sudo log: {error}"),
        };
        assert!(
            logged.trim().is_empty(),
            "mkdir or chown must not run after an intermediate symlink refusal: {logged}"
        );
        return;
    }

    assert!(should_create);
    assert!(
        output.status.success(),
        "an ordinary directory tree should succeed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let logged = dir.read_to_string("sudo.log").expect("read fake sudo log");
    assert!(logged.contains("sudo mkdir -p "), "{logged}");
    assert!(logged.contains("sudo chown ubuntu "), "{logged}");
}

#[test]
fn create_cache_directories_command_escapes_special_characters() {
    let cmd = create_cache_directories_command("/mnt/mriya cache", "ubuntu");

    // Verify the full path is properly escaped (each complete path is escaped,
    // so the result is `'/mnt/mriya cache/cargo'` not `'/mnt/mriya cache'/cargo`)
    assert!(
        cmd.contains("'/mnt/mriya cache/cargo'"),
        "expected properly escaped full path, got: {cmd}"
    );
}

/// A transfer with no attached cache must not exclude a project directory that
/// happens to sit below the configured mount path.
#[rstest]
fn build_rsync_args_transfers_project_directories_without_a_cache(base_config: SyncConfig) {
    let config = SyncConfig {
        remote_path: String::from("/work"),
        volume_mount_path: String::from("/work/cache"),
        ssh_identity_file: None,
        ..base_config
    };
    let syncer = Syncer::new(config, ProcessCommandRunner).expect("config should validate");
    let destination = SyncDestination::Remote {
        user: String::from("ubuntu"),
        host: String::from("1.2.3.4"),
        port: 2222,
        path: Utf8PathBuf::from("/work"),
    };

    let args = syncer
        .build_rsync_args_with_state(
            Utf8Path::new("/"),
            &destination,
            &super::super::cache_sync::SyncState {
                env: &mockable::DefaultEnv,
                has_attached_cache: false,
            },
        )
        .expect("args should build");

    assert!(
        !args.iter().any(|arg| arg.to_str() == Some("/cache")),
        "an unattached cache must not be excluded: {args:?}"
    );
}

/// A line break in the mount path would truncate the status report, so it is
/// refused before any script is generated from the path.
#[rstest]
#[case::newline("/mriya\nbroken")]
#[case::carriage_return("/mriya\rbroken")]
fn a_mount_path_with_a_line_break_is_refused(base_config: SyncConfig, #[case] mount_path: &str) {
    let config = SyncConfig {
        volume_mount_path: String::from(mount_path),
        ..base_config
    };

    let result = Syncer::new(config, ProcessCommandRunner);

    assert!(
        matches!(
            result,
            Err(SyncError::MountPathLineBreak { ref field })
                if field.as_str() == "volume_mount_path"
        ),
        "a line break in the mount path must be refused as a single-line violation"
    );
}
