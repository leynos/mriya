//! Tests for the cache-release shell payload and status description.

use rstest::rstest;

use super::{
    super::{
        RemoteCommandOutput,
        remote_command::{
            DeclaredPath,
            RootGuard,
            build_guarded_remote_command_with_identity,
            release_cache_command,
            remote_status_detail,
            workspace_rsync_path,
        },
    },
    fixtures::base_config,
};
use crate::sync::SyncConfig;

#[rstest]
#[case("/mriya", "sync; if mountpoint -q /mriya; then sudo umount /mriya; fi")]
#[case(
    "/mnt/mriya cache",
    "sync; if mountpoint -q '/mnt/mriya cache'; then sudo umount '/mnt/mriya cache'; fi"
)]
fn release_cache_command_escapes_the_mount_path(#[case] mount_path: &str, #[case] expected: &str) {
    let command = release_cache_command(mount_path);
    assert_eq!(command, expected);
}

#[rstest]
#[case(Some(0), "", "remote command exited with status 0")]
#[case(Some(1), " boom\n", "remote command exited with status 1: boom")]
#[case(None, "", "remote command terminated without an exit status")]
#[case(
    None,
    " boom\n",
    "remote command terminated without an exit status: boom"
)]
fn remote_status_detail_describes_every_outcome(
    #[case] exit_code: Option<i32>,
    #[case] stderr: &str,
    #[case] expected: &str,
) {
    let output = RemoteCommandOutput {
        exit_code,
        stdout: String::new(),
        stderr: stderr.to_owned(),
        stdout_truncated: false,
        stderr_truncated: false,
    };
    assert_eq!(remote_status_detail(&output), expected);
}

#[rstest]
fn workspace_rsync_path_runs_the_guard_anchored_on_an_open_descriptor() {
    let wrapper = workspace_rsync_path(&RootGuard::new("/srv/workspace", None), None);

    assert_eq!(
        wrapper,
        concat!(
            "sh -c 'root=$1; shift; ",
            "if [ -L \"$root\" ]; then printf '\\''mriya: symbolic link component: %s\\n'\\'' \"$root\" >&2; exit 42; fi; ",
            "if '\\!' [ -d \"$root\" ]; then printf '\\''mriya: workspace root is not a directory: %s\\n'\\'' \"$root\" >&2; exit 1; fi; ",
            "exec 9< \"$root\" || exit 1; ",
            "if [ -L \"$root\" ] || '\\!' [ \"$root\" -ef /proc/self/fd/9 ]; then ",
            "printf '\\''mriya: symbolic link component: %s\\n'\\'' \"$root\" >&2; exit 42; fi; ",
            "cd /proc/self/fd/9 || exit 1; exec rsync \"$@\"' mriya /srv/workspace"
        )
    );
}

#[rstest]
fn workspace_rsync_path_escapes_a_difficult_root() {
    let wrapper = workspace_rsync_path(&RootGuard::new("/tmp/we ird'ws", None), None);

    assert!(
        wrapper.ends_with(" mriya '/tmp/we ird'\\''ws'"),
        "the root must be one shell operand: {wrapper}"
    );
}

#[rstest]
fn workspace_rsync_path_runs_the_same_guard_before_rsync() {
    let wrapper = workspace_rsync_path(&RootGuard::new("/remote", None), None);

    assert!(
        wrapper.starts_with("sh -c 'root=$1; shift; if [ -L \"$root\" ]"),
        "the wrapper must run the guard under sh -c: {wrapper}"
    );
    assert!(
        wrapper.ends_with("cd /proc/self/fd/9 || exit 1; exec rsync \"$@\"' mriya /remote"),
        "the wrapper must pass the root and exec the remote rsync: {wrapper}"
    );
}

#[rstest]
fn workspace_rsync_path_checks_identity_and_declared_path_before_rsync() {
    let wrapper = workspace_rsync_path(
        &RootGuard::new("/remote", Some("12:34")),
        Some(DeclaredPath::new("results link/file")),
    );

    for fragment in [
        "expected_root_identity=",
        "12:34",
        "actual_root_identity=$(stat -L -c",
        "%d:%i",
        "mriya: workspace root changed",
        "./results link",
        "./results link/file",
        "declared_path=",
        "results link/file",
        "rsync: link_stat",
        "exit 23",
        "exec rsync",
    ] {
        assert!(
            wrapper.contains(fragment),
            "expected `{fragment}` in {wrapper}"
        );
    }
}

#[rstest]
fn guarded_remote_commands_keep_cache_routing_before_the_root_guard(
    #[from(base_config)] config_base: SyncConfig,
) {
    let config = SyncConfig {
        remote_path: String::from("/remote/path"),
        route_build_caches: true,
        create_cache_directories: false,
        ..config_base
    };

    let command = build_guarded_remote_command_with_identity(
        &config,
        &RootGuard::new("/remote/path", None),
        "find . -type f",
    );

    let mount = command
        .find("mountpoint -q /mriya")
        .expect("cache routing preamble");
    let guard = command.find("root=/remote/path;").expect("root guard");
    let anchored = command
        .find("cd /proc/self/fd/9 || exit 1; cd . || exit 1;")
        .expect("anchored cd");
    let payload = command.find("find . -type f").expect("payload");
    assert!(
        mount < guard && guard < anchored && anchored < payload,
        "{command}"
    );
}
