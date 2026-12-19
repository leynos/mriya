//! Streaming-runner coverage for hiding the cache guard's started marker.
//!
//! A real subprocess is required because `StreamingCommandRunner` forwards
//! stderr to the process stream as it arrives. The parent test spawns this test
//! binary again with an environment marker and a fake `ssh` script, then
//! inspects the captured child's actual forwarded streams.

#![cfg(unix)]

use std::process::Command;

use cap_std::{
    ambient_authority,
    fs::{Dir, PermissionsExt as _},
};
use rstest::rstest;
use tempfile::TempDir;

use super::{
    super::*,
    fixtures::{base_config, networking},
};

/// Environment variable naming the fake SSH executable for the child test.
const FAKE_SSH_ENV: &str = "MRIYA_GUARD_STREAMING_FAKE_SSH";
/// Environment variable naming the file where the fake SSH writes its marker.
const MARKER_FILE_ENV: &str = "MRIYA_GUARD_STREAMING_MARKER_FILE";
/// Environment variable that turns the child test case into the probe.
const CHILD_ENV: &str = "MRIYA_GUARD_STREAMING_CHILD";

/// A fake `ssh` that imitates the guard, a workload, and the workload's own
/// marker echoing.
///
/// It reads the started marker from the last argument (the remote command),
/// writes it to the marker file, emits an unterminated SSH startup warning,
/// prints the marker once as the guard's fresh-line protocol record, then
/// emits workload output with the same marker on both streams. The protocol
/// line must be hidden from forwarded stderr while the warning and workload
/// copy survive.
const FAKE_SSH_SCRIPT: &str = concat!(
    "#!/bin/sh\n",
    "last=\n",
    "for arg in \"$@\"; do last=$arg; done\n",
    "marker=$(printf '%s\\n' \"$last\" | sed -n ",
    "'s/.*\\(MRIYA_CACHE_GUARD=started:[0-9a-f][0-9a-f]*\\).*/\\1/p' | head -n 1)\n",
    "[ -n \"$marker\" ] || exit 3\n",
    "printf '%s\\n' \"$marker\" >> \"$MRIYA_GUARD_STREAMING_MARKER_FILE\"\n",
    "printf 'notice: ssh rc banner' >&2\n",
    "printf '\\n%s\\n' \"$marker\" >&2\n",
    "printf 'workload-out\\n'\n",
    "printf 'workload-err\\n' >&2\n",
    "printf '%s\\n' \"$marker\" >&2\n",
    "printf '%s\\n' \"$marker\"\n",
    "exit 0\n",
);

/// Counts complete lines equal to `marker` in `text`.
fn marker_lines(text: &str, marker: &str) -> usize {
    text.lines().filter(|line| *line == marker).count()
}

/// Runs the child probe and checks the forwarded streams.
#[rstest]
fn streaming_cache_command_hides_only_the_protocol_marker() {
    let sandbox = TempDir::new().expect("the sandbox should be created");
    let dir = Dir::open_ambient_dir(sandbox.path(), ambient_authority())
        .expect("the sandbox should open");
    dir.write("fake-ssh", FAKE_SSH_SCRIPT)
        .expect("the fake ssh script should be written");
    dir.set_permissions("fake-ssh", cap_std::fs::Permissions::from_mode(0o755))
        .expect("the fake ssh script should be executable");
    let script_path = sandbox.path().join("fake-ssh");
    let marker_path = sandbox.path().join("marker.txt");

    let output = Command::new(std::env::current_exe().expect("test binary path"))
        .arg("--nocapture")
        .arg("streaming_cache_child_probe")
        .env(CHILD_ENV, "1")
        .env(FAKE_SSH_ENV, &script_path)
        .env(MARKER_FILE_ENV, &marker_path)
        .output()
        .expect("the child test process should run");

    assert!(
        output.status.success(),
        "child probe failed\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let marker_text = dir
        .read_to_string("marker.txt")
        .expect("the fake ssh should record its marker");
    let marker = marker_text.trim();
    assert!(
        marker.starts_with("MRIYA_CACHE_GUARD=started:"),
        "fake ssh should extract the started marker: {marker:?}"
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(
        marker_lines(&stdout, marker),
        1,
        "the workload's stdout marker must be forwarded: {stdout}"
    );
    assert_eq!(
        marker_lines(&stderr, marker),
        1,
        "only the workload's stderr marker may reach the terminal: {stderr}"
    );
    assert!(stdout.contains("workload-out"), "stdout: {stdout}");
    assert!(stderr.contains("workload-err"), "stderr: {stderr}");
}

/// Child probe invoked by [`streaming_cache_command_hides_only_the_protocol_marker`].
///
/// Without the child environment variable this is a no-op so a normal test run
/// executes it harmlessly.
#[rstest]
fn streaming_cache_child_probe(
    base_config: SyncConfig,
    networking: crate::backend::InstanceNetworking,
) {
    if std::env::var_os(CHILD_ENV).is_none() {
        return;
    }
    let script = std::env::var_os(FAKE_SSH_ENV).expect("the child needs the fake ssh path");
    let marker_file =
        std::env::var_os(MARKER_FILE_ENV).expect("the child needs the marker file path");
    let config = SyncConfig {
        ssh_bin: script.to_string_lossy().into_owned(),
        ssh_identity_file: None,
        ..base_config
    };
    let syncer =
        Syncer::new(config, StreamingCommandRunner).expect("the child config should validate");
    let routing = CacheRouting::Required {
        device: String::from("/dev/sdb"),
    };
    let call = CachedRemoteCommand {
        command: "echo workload",
        routing: &routing,
    };
    let output = syncer
        .run_remote_with_cache_env(&networking, &call, &mockable::DefaultEnv)
        .expect("the streaming cache command should complete");
    assert_eq!(output.exit_code, Some(0));

    let marker_path = camino::Utf8PathBuf::from_path_buf(std::path::PathBuf::from(marker_file))
        .expect("the marker path should be UTF-8");
    let parent = marker_path
        .parent()
        .expect("the marker needs a parent directory");
    let file_name = marker_path
        .file_name()
        .expect("the marker needs a file name");
    let directory = cap_std::fs::Dir::open_ambient_dir(parent, cap_std::ambient_authority())
        .expect("the marker directory should open");
    let marker_text = directory
        .read_to_string(file_name)
        .expect("the fake ssh should record the marker");
    let marker = marker_text.trim();
    assert_eq!(
        marker_lines(&output.stderr, marker),
        1,
        "captured stderr keeps only the workload's marker: {output:?}"
    );
    assert_eq!(
        marker_lines(&output.stdout, marker),
        1,
        "captured stdout keeps the workload's marker: {output:?}"
    );
    assert!(output.stderr.contains("workload-err"));
    assert!(output.stdout.contains("workload-out"));
}
