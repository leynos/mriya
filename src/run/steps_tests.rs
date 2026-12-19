//! Unit tests for the cache-mount shell script's workspace guard.

#[cfg(unix)]
use std::process::{Command, Output};

#[cfg(unix)]
use super::steps::mount_script_with_workspace_guard;

/// Runs the guard under `/bin/sh` with a fake `readlink` that reports
/// `resolved`.
///
/// A shell function shadows the real `readlink` for this script only, so the
/// test exercises the guard's shell logic on every Unix host without depending
/// on the host's `readlink` implementation.
#[cfg(unix)]
fn run_guard(remote_path: &str, resolved: &str) -> Output {
    let guard = mount_script_with_workspace_guard("echo mount-ran", remote_path);
    let script = format!("readlink() {{ printf '%s\\n' \"$FAKE_RESOLVED\"; }}\n{guard}");
    Command::new("/bin/sh")
        .arg("-c")
        .arg(script)
        .env("FAKE_RESOLVED", resolved)
        .output()
        .expect("the shell should start")
}

/// Equivalent spellings compare against the lexically normalized path, so
/// `/work/.` passes when it resolves to `/work`.
#[cfg(unix)]
#[test]
fn workspace_guard_accepts_equivalent_spellings() {
    for (remote_path, resolved) in [
        ("/work/.", "/work"),
        ("/work//", "/work"),
        ("/work/./sub", "/work/sub"),
    ] {
        let output = run_guard(remote_path, resolved);
        let stdout = String::from_utf8_lossy(&output.stdout);

        assert!(
            output.status.success(),
            "the guard should pass for {remote_path}: {stdout}"
        );
        assert!(
            stdout.contains("mount-ran"),
            "the mount script should run after the guard passes for {remote_path}: {stdout}"
        );
        assert!(
            !stdout.contains("workspace-aliased"),
            "an equivalent spelling must not report an alias: {stdout}"
        );
    }
}

/// A workspace that resolves through a symlink is refused before the mount
/// script runs, even when written with a trailing dot.
#[cfg(unix)]
#[test]
fn workspace_guard_refuses_a_symlinked_path() {
    for (remote_path, resolved) in [
        ("/work/alias", "/srv/real"),
        ("/work/alias/.", "/srv/real"),
        ("/work", "/srv/work"),
    ] {
        let output = run_guard(remote_path, resolved);
        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);

        assert!(
            output.status.success(),
            "the guard reports the refusal as a status line: {stderr}"
        );
        assert!(
            stdout.contains("MRIYA_CACHE_STATUS=workspace-aliased"),
            "a symlinked workspace must be refused for {remote_path}: {stdout}"
        );
        assert!(
            !stdout.contains("mount-ran"),
            "the mount script must not run after an alias refusal: {stdout}"
        );
        assert!(
            stderr.contains("resolves to"),
            "the alias diagnostic should reach stderr: {stderr}"
        );
    }
}

/// A missing resolution is a refusal rather than a pass, because an empty
/// value cannot prove the workspace is not reached through a symlink.
#[cfg(unix)]
#[test]
fn workspace_guard_refuses_an_unresolved_path() {
    let output = run_guard("/work", "");
    let stdout = String::from_utf8_lossy(&output.stdout);

    assert!(
        stdout.contains("MRIYA_CACHE_STATUS=workspace-aliased"),
        "an unresolved workspace must be refused: {stdout}"
    );
    assert!(
        !stdout.contains("mount-ran"),
        "the mount script must not run when resolution failed: {stdout}"
    );
}

/// The guard is part of the mount call itself, so disabling cache directory
/// creation does not disable the workspace alias check.
#[test]
fn mount_script_keeps_the_workspace_guard_when_directory_creation_is_disabled() {
    let config = crate::sync::SyncConfig {
        rsync_bin: String::from("rsync"),
        ssh_bin: String::from("ssh"),
        ssh_user: String::from("ubuntu"),
        remote_path: String::from("/work/."),
        ssh_batch_mode: true,
        ssh_strict_host_key_checking: false,
        ssh_known_hosts_file: String::from("/dev/null"),
        ssh_identity_file: None,
        volume_mount_path: String::from("/mriya"),
        route_build_caches: true,
        create_cache_directories: false,
    };
    let script =
        super::steps::guarded_mount_script(&config, "11111111-1111-1111-1111-111111111111");

    assert!(
        script.contains("MRIYA_CACHE_STATUS=workspace-aliased"),
        "the mount script must carry the workspace guard: {script}"
    );
    assert!(
        script.contains("readlink -m"),
        "the guard must resolve the workspace before mounting: {script}"
    );
    assert!(
        script.contains("/work"),
        "the guard must name the configured workspace: {script}"
    );
}
