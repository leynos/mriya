//! Executes the cache-mount payload built by [`mount_cache_command`].
//!
//! The generated command encodes a status contract that a substring check
//! cannot verify: the path must be a mount point afterwards, a remote 255 must
//! not escape to the SSH client, and a failed mount that another mount made
//! moot must report success. These tests run the payload under `/bin/sh` with
//! stubbed `mountpoint`, `sudo` and `mount` executables, so each rule is proven
//! by behaviour rather than by the presence of text.

use std::process::Command;

use cap_std::{
    ambient_authority,
    fs::{Dir, Permissions, PermissionsExt},
};
use rstest::rstest;
use tempfile::TempDir;

use super::{super::mount_cache_command, fixtures::base_config};
use crate::sync::SyncConfig;

/// One scripted mount outcome and the status the payload must report.
#[derive(Clone, Copy, Debug)]
struct MountScript {
    /// Whether the mount path is already a mount point.
    initially_mounted: bool,
    /// Status the stubbed `mount` exits with.
    mount_exit: i32,
    /// Whether the stubbed `mount` leaves the path mounted.
    mount_marks_mounted: bool,
    /// Status the shell payload must report.
    expected: i32,
}

/// A payload that sees an existing mount reports success without mounting.
#[rstest]
#[case::already_mounted(MountScript {
    initially_mounted: true,
    mount_exit: 0,
    mount_marks_mounted: false,
    expected: 0,
})]
/// A failed mount that leaves the path unmounted reports its own status.
#[case::mount_fails(MountScript {
    initially_mounted: false,
    mount_exit: 32,
    mount_marks_mounted: false,
    expected: 32,
})]
/// The SSH client's reserved 255 never escapes the payload.
#[case::ssh_reserved_status(MountScript {
    initially_mounted: false,
    mount_exit: 255,
    mount_marks_mounted: false,
    expected: 1,
})]
/// A mount that claims success without mounting is a failure.
#[case::success_without_mount(MountScript {
    initially_mounted: false,
    mount_exit: 0,
    mount_marks_mounted: false,
    expected: 1,
})]
/// A failed mount that another mount made usable is a success.
#[case::concurrent_mount(MountScript {
    initially_mounted: false,
    mount_exit: 32,
    mount_marks_mounted: true,
    expected: 0,
})]
fn reports_the_mount_state_after_the_payload(base_config: SyncConfig, #[case] script: MountScript) {
    let status = run_payload(base_config, script);
    assert_eq!(
        status,
        Some(script.expected),
        "the payload must report status {} for {script:?}",
        script.expected
    );
}

/// Runs the mount payload in a sandbox whose stubs answer for the real tools.
///
/// The mount path lives inside the sandbox, so the `mkdir -p` the payload runs
/// through the `sudo` stub never touches a real mount point.
fn run_payload(base_config: SyncConfig, script: MountScript) -> Option<i32> {
    let sandbox = TempDir::new().expect("the sandbox should be created");
    let dir = Dir::open_ambient_dir(sandbox.path(), ambient_authority())
        .expect("the sandbox should open");
    dir.create_dir("bin")
        .expect("the stub directory should be created");
    write_stub(&dir, "mountpoint", MOUNTPOINT_STUB);
    write_stub(&dir, "sudo", SUDO_STUB);
    write_stub(&dir, "mount", MOUNT_STUB);

    let state = sandbox.path().join("state");
    if script.initially_mounted {
        dir.write("state", "mounted")
            .expect("the initial state should be written");
    }
    let config = SyncConfig {
        volume_mount_path: sandbox.path().join("mnt").to_string_lossy().into_owned(),
        create_cache_directories: false,
        ..base_config
    };
    let path = format!(
        "{}:{}",
        sandbox.path().join("bin").display(),
        std::env::var("PATH").unwrap_or_default()
    );

    Command::new("/bin/sh")
        .arg("-c")
        .arg(mount_cache_command(&config))
        .env("PATH", path)
        .env("MRIYA_STUB_STATE", &state)
        .env(
            "MRIYA_STUB_MARKS",
            if script.mount_marks_mounted { "1" } else { "0" },
        )
        .env("MRIYA_STUB_MOUNT_EXIT", script.mount_exit.to_string())
        .status()
        .expect("the payload should run")
        .code()
}

/// Writes an executable stub into the sandbox's `bin` directory.
fn write_stub(dir: &Dir, name: &str, body: &str) {
    let path = format!("bin/{name}");
    dir.write(&path, body).expect("the stub should be written");
    dir.set_permissions(&path, Permissions::from_mode(0o755))
        .expect("the stub should be executable");
}

/// Reports whether the sandbox state marks the path as mounted.
const MOUNTPOINT_STUB: &str = concat!(
    "#!/bin/sh\n",
    "state=$(cat \"$MRIYA_STUB_STATE\" 2>/dev/null)\n",
    "[ \"$state\" = \"mounted\" ]\n"
);

/// Runs its arguments, standing in for passwordless `sudo`.
const SUDO_STUB: &str = concat!("#!/bin/sh\n", "exec \"$@\"\n");

/// Applies the scripted exit status and optional mounted state.
const MOUNT_STUB: &str = concat!(
    "#!/bin/sh\n",
    "if [ \"$MRIYA_STUB_MARKS\" = \"1\" ]; then ",
    "printf 'mounted' > \"$MRIYA_STUB_STATE\"; fi\n",
    "exit \"$MRIYA_STUB_MOUNT_EXIT\"\n"
);
