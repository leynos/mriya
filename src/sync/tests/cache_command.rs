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
fn a_mount_path_with_a_line_break_is_refused(base_config: SyncConfig) {
    let config = SyncConfig {
        volume_mount_path: String::from("/mriya\nbroken"),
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
