//! Unit tests for the cache-mount shell script's workspace guard.

#[cfg(unix)]
use std::process::{Command, Output};

#[cfg(unix)]
use rstest::rstest;

#[cfg(unix)]
use super::steps::mount_script_with_workspace_guard;

/// Runs the guard under `/bin/sh` with a fake `readlink` that reports the
/// configured resolutions for the workspace and cache mount paths.
///
/// A shell function shadows the real `readlink` for this script only, so the
/// test exercises the guard's shell logic on every Unix host without depending
/// on the host's `readlink` implementation.
#[cfg(unix)]
fn run_guard(
    remote_path: &str,
    mount_path: &str,
    workspace_resolved: &str,
    mount_resolved: &str,
) -> Output {
    let guard = mount_script_with_workspace_guard("echo mount-ran", remote_path, mount_path);
    let script = format!(
        concat!(
            "readlink() {{\n",
            "  for mriya_arg in \"$@\"; do mriya_target=$mriya_arg; done\n",
            "  if [ \"$mriya_target\" = \"$FAKE_WORKSPACE_PATH\" ]; then\n",
            "    printf '%s\\n' \"$FAKE_WORKSPACE_RESOLVED\"\n",
            "  else\n",
            "    printf '%s\\n' \"$FAKE_MOUNT_RESOLVED\"\n",
            "  fi\n",
            "}}\n",
            "{guard}"
        ),
        guard = guard,
    );
    Command::new("/bin/sh")
        .arg("-c")
        .arg(script)
        .env("FAKE_WORKSPACE_PATH", remote_path)
        .env("FAKE_WORKSPACE_RESOLVED", workspace_resolved)
        .env("FAKE_MOUNT_RESOLVED", mount_resolved)
        .output()
        .expect("the shell should start")
}

/// Equivalent workspace and mount spellings compare against their normalized
/// paths, so `/work/.` and `/mriya/.` pass when they resolve without aliases.
#[cfg(unix)]
#[rstest]
#[case::trailing_dot("/work/.", "/mriya", "/work", "/mriya")]
#[case::double_slash("/work//", "/mriya", "/work", "/mriya")]
#[case::dot_segment("/work/./sub", "/mriya", "/work/sub", "/mriya")]
#[case::mount_trailing_dot("/work", "/mriya/.", "/work", "/mriya")]
#[case::mount_double_slash("/work", "/mriya//", "/work", "/mriya")]
#[case::mount_dot_segment("/work", "/mriya/./cache", "/work", "/mriya/cache")]
fn workspace_guard_accepts_equivalent_spellings(
    #[case] remote_path: &str,
    #[case] mount_path: &str,
    #[case] workspace_resolved: &str,
    #[case] mount_resolved: &str,
) {
    let output = run_guard(remote_path, mount_path, workspace_resolved, mount_resolved);
    let stdout = String::from_utf8_lossy(&output.stdout);

    assert!(
        output.status.success(),
        "the guard should pass for {remote_path} at {mount_path}: {stdout}"
    );
    assert!(
        stdout.contains("mount-ran"),
        "the mount script should run for {remote_path} at {mount_path}: {stdout}"
    );
    assert!(
        !stdout.contains("aliased"),
        "an equivalent spelling must not report an alias: {stdout}"
    );
}

/// A workspace that resolves through a symlink is refused before the mount
/// script runs, even when written with a trailing dot.
#[cfg(unix)]
#[rstest]
#[case::symlink("/work/alias", "/srv/real")]
#[case::trailing_dot("/work/alias/.", "/srv/real")]
#[case::workspace_root_resolves_elsewhere("/work", "/srv/work")]
fn workspace_guard_refuses_a_symlinked_path(#[case] remote_path: &str, #[case] resolved: &str) {
    let output = run_guard(remote_path, "/mriya", resolved, "/mriya");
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

/// A cache mount path that resolves through a symlink is refused even when the
/// workspace itself is not aliased.
#[cfg(unix)]
#[test]
fn workspace_guard_refuses_an_aliased_mount_path() {
    let output = run_guard("/work", "/alias/cache", "/work", "/work/cache");
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);

    assert!(
        output.status.success(),
        "the guard reports the refusal as a status line: {stderr}"
    );
    assert!(
        stdout.contains("MRIYA_CACHE_STATUS=mount-aliased"),
        "an aliased cache mount must be refused: {stdout}"
    );
    assert!(
        !stdout.contains("mount-ran"),
        "the mount script must not run after a mount alias refusal: {stdout}"
    );
    assert!(
        stderr.contains("cache mount path") && stderr.contains("resolves to"),
        "the alias diagnostic should reach stderr: {stderr}"
    );
}

/// A missing resolution is a refusal rather than a pass, because an empty
/// value cannot prove the workspace is not reached through a symlink.
#[cfg(unix)]
#[test]
fn workspace_guard_refuses_an_unresolved_path() {
    let output = run_guard("/work", "/mriya", "", "/mriya");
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
        script.contains("MRIYA_CACHE_STATUS=mount-aliased"),
        "the mount script must carry the cache mount alias guard: {script}"
    );
    assert!(
        script.contains("readlink -m"),
        "the guard must resolve both configured paths before mounting: {script}"
    );
    assert!(
        script.contains("/work"),
        "the guard must name the configured workspace: {script}"
    );
    assert!(
        script.contains("/mriya"),
        "the guard must name the configured cache mount path: {script}"
    );
}
