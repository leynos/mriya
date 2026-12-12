//! Tests for the cache mount and directory-creation commands.

use camino::Utf8Path;
use rstest::rstest;

use super::{super::*, fixtures::base_config};

#[rstest]
fn mount_cache_command_reports_an_existing_mount_as_success(base_config: SyncConfig) {
    let command = mount_cache_command(&base_config);

    for fragment in [
        "if mountpoint -q /mriya 2>/dev/null; then status=0; else",
        "sudo mkdir -p /mriya",
        "sudo mount /dev/vdb /mriya",
        concat!(
            "if mountpoint -q /mriya 2>/dev/null; then status=0; ",
            "elif [ \"$status\" -eq 0 ]; then status=1; fi; fi"
        ),
        "if [ \"$status\" -eq 255 ]; then exit 1; fi",
        "exit \"$status\"",
    ] {
        assert!(
            command.contains(fragment),
            "expected '{fragment}' in {command}"
        );
    }
    assert!(
        !command.contains("sudo mount /dev/vdb /mriya 2>/dev/null"),
        "mount stderr must reach the caller: {command}"
    );
}

#[rstest]
fn mount_cache_command_creates_directories_on_either_successful_path(base_config: SyncConfig) {
    let command = mount_cache_command(&base_config);

    assert!(
        command.contains(concat!(
            "if mountpoint -q /mriya 2>/dev/null; then status=0; ",
            "elif [ \"$status\" -eq 0 ]; then status=1; fi; fi;"
        )),
        "a successful mount that leaves the path unmounted must report failure: {command}"
    );
    let missing = format!(
        concat!(
            "directory creation must follow the status check, so an ",
            "already-mounted path still receives its directories: {command}"
        ),
        command = command
    );
    assert!(
        command.contains("if [ \"$status\" -eq 0 ]; then sudo mkdir -p"),
        "{missing}"
    );
    for subdir in CACHE_SUBDIRECTORIES {
        let expected = format!("/mriya/{subdir}");
        assert!(
            command.contains(&expected),
            "expected '{expected}' in {command}"
        );
    }
}

#[rstest]
fn mount_cache_command_can_skip_directory_creation(base_config: SyncConfig) {
    let cfg = SyncConfig {
        create_cache_directories: false,
        ..base_config
    };
    let command = mount_cache_command(&cfg);

    assert!(
        !command.contains("/mriya/cargo"),
        "no cache subdirectory may be created: {command}"
    );
    assert!(
        command.contains("exit \"$status\""),
        "the mount status must still be reported: {command}"
    );
}

#[rstest]
fn mount_cache_command_escapes_the_mount_path(base_config: SyncConfig) {
    let cfg = SyncConfig {
        volume_mount_path: String::from("/mnt/mriya cache"),
        ..base_config
    };
    let command = mount_cache_command(&cfg);

    assert!(
        command.contains("mountpoint -q '/mnt/mriya cache'"),
        "the mount path must be shell escaped: {command}"
    );
    assert!(
        command.contains("sudo mount /dev/vdb '/mnt/mriya cache'"),
        "the mount target must be shell escaped: {command}"
    );
}

// Tests for create_cache_directories_command

#[test]
fn create_cache_directories_command_includes_all_subdirectories() {
    use super::super::CACHE_SUBDIRECTORIES;

    let cmd = create_cache_directories_command("/mriya", "ubuntu");

    // Verify all expected subdirectories are present using the production constant
    for subdir in CACHE_SUBDIRECTORIES {
        let expected = format!("/mriya/{subdir}");
        assert!(
            cmd.contains(&expected),
            "expected '{expected}' to be in command, got: {cmd}"
        );
    }

    // Verify it uses sudo mkdir -p for idempotency (sudo required because
    // the mount point is root-owned after mounting)
    assert!(
        cmd.starts_with("sudo mkdir -p "),
        "expected sudo mkdir -p prefix, got: {cmd}"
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
