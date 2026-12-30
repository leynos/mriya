//! Argument-shape tests for the reverse rsync transfer.
//!
//! These tests pin the exact rsync flags collection relies on: secluded
//! arguments, a guarded source at `.`, a NUL-delimited `--files-from` list,
//! recursive directory copy, safe links, an I/O timeout, a guarded
//! `--rsync-path` wrapper, a collection-only SSH `ConnectTimeout`, and no
//! `--delete` or `.gitignore` filter. They also prove a relative local
//! destination is refused before any command runs and the temporary list is
//! cleaned up.

use camino::{Utf8Path, Utf8PathBuf};
use mriya::{
    sync::{
        COLLECTION_CONNECT_TIMEOUT_SECONDS,
        COLLECTION_IO_TIMEOUT_SECONDS,
        SyncConfig,
        SyncError,
        Syncer,
    },
    test_support::ScriptedRunner,
};
use rstest::rstest;

use super::{
    fetch_support::{config, destination_entries, networking, string_args, temp_destination},
    rsh_tokens::rsh_tokens,
};

#[test]
fn fetch_uses_the_reverse_transfer_flags_and_remote_anchor() {
    let runner = ScriptedRunner::new();
    runner.push_success();
    let syncer = Syncer::new(config(), runner.clone()).expect("config validates");
    let (_temp, destination) = temp_destination();

    syncer
        .fetch(&networking(), "results", &destination)
        .expect("the scripted fetch succeeds");

    let invocations = runner.invocations();
    let invocation = invocations.first().expect("one rsync call");
    assert_eq!(invocation.program, "rsync");
    let args = string_args(&invocation.args);
    assert_reverse_flags(&args, &destination);
    let terminator = args.iter().position(|arg| arg == "--").expect("-- present");
    assert_eq!(
        args.get(terminator + 1).map(String::as_str),
        Some("ubuntu@127.0.0.1:."),
        "the remote operand must be a guarded workspace dot"
    );
    let rsync_path = args
        .iter()
        .position(|arg| arg == "--rsync-path")
        .and_then(|index| args.get(index + 1))
        .expect("--rsync-path guard is passed");
    assert!(
        rsync_path.contains("root=$1; shift;")
            && rsync_path.contains("[ -L \"$root\" ]")
            && rsync_path.ends_with(" mriya /remote")
            && rsync_path.contains("/proc/self/fd/9"),
        "the rsync remote wrapper must anchor the workspace root: {rsync_path}"
    );
    assert_eq!(
        args.get(terminator + 2).map(String::as_str),
        Some(destination.as_str()),
        "the local destination must be absolute"
    );
    assert_eq!(
        destination_entries(&destination),
        Vec::<String>::new(),
        "the temporary files-from list must be removed after the transfer"
    );
}

/// Asserts the transfer carries the reverse-rsync flags and cleans up its
/// temporary list.
fn assert_reverse_flags(args: &[String], destination: &Utf8PathBuf) {
    for flag in [
        "-a",
        "-r",
        "-s",
        "--relative",
        "--safe-links",
        "--from0",
        &format!("--timeout={COLLECTION_IO_TIMEOUT_SECONDS}"),
        "--rsh",
        "--",
    ] {
        assert!(
            args.iter().any(|arg| arg == flag),
            "expected `{flag}` in {args:?}"
        );
    }
    let list_path = args
        .iter()
        .find_map(|arg| arg.strip_prefix("--files-from="))
        .expect("a --files-from list is passed");
    assert_eq!(
        Utf8Path::new(list_path).parent(),
        Some(destination.as_path()),
        "the temporary list must live in the destination: {list_path}"
    );
    assert!(
        Utf8Path::new(list_path)
            .file_name()
            .is_some_and(|name| name.starts_with(".mriya-files-from-")),
        "the list must use the temporary hidden name: {list_path}"
    );
    assert!(
        !args.iter().any(|arg| arg == "--delete"),
        "collection must not delete: {args:?}"
    );
    assert!(
        !args.iter().any(|arg| arg.contains(".gitignore")),
        "collection must not apply the workspace filter: {args:?}"
    );
}

#[rstest]
#[case::dot_inside("/tmp/./workspace", "/tmp/workspace")]
#[case::trailing_dot("/tmp/workspace/.", "/tmp/workspace")]
#[case::leading_dot("/./workspace", "/workspace")]
#[case::only_dot(".", ".")]
#[case::root("/", "/")]
#[case::double_slash("/tmp//workspace/", "/tmp/workspace")]
fn fetch_normalizes_dot_components_in_the_workspace_operand(
    #[case] remote_path: &str,
    #[case] expected_root: &str,
) {
    let runner = ScriptedRunner::new();
    runner.push_success();
    let syncer = Syncer::new(
        SyncConfig {
            remote_path: String::from(remote_path),
            ..config()
        },
        runner.clone(),
    )
    .expect("configuration with a dot component must validate");
    let (_temp, destination) = temp_destination();

    syncer
        .fetch(&networking(), "results", &destination)
        .expect("the scripted fetch succeeds");

    let invocation = runner
        .invocations()
        .into_iter()
        .next()
        .expect("rsync called");
    let args = string_args(&invocation.args);
    let terminator = args.iter().position(|arg| arg == "--").expect("-- present");
    assert_eq!(
        args.get(terminator + 1).map(String::as_str),
        Some("ubuntu@127.0.0.1:."),
        "the guarded rsync source is a workspace dot"
    );
    let rsync_path = args
        .iter()
        .position(|arg| arg == "--rsync-path")
        .and_then(|index| args.get(index + 1))
        .expect("--rsync-path guard is present");
    let normalized_suffix = format!(" mriya {expected_root}");
    assert!(
        rsync_path.ends_with(&normalized_suffix) && rsync_path.contains("root=$1; shift;"),
        "the guard must use the normalized root `{normalized_suffix}`: {rsync_path}"
    );
}

#[test]
fn fetch_adds_a_collection_only_connect_timeout_after_the_shared_options() {
    let runner = ScriptedRunner::new();
    runner.push_success();
    let syncer = Syncer::new(config(), runner.clone()).expect("config validates");
    let (_temp, destination) = temp_destination();

    syncer
        .fetch(&networking(), "results", &destination)
        .expect("the scripted fetch succeeds");

    let invocation = runner
        .invocations()
        .into_iter()
        .next()
        .expect("rsync called");
    let tokens = rsh_tokens(&invocation.args).expect("--rsh tokens are present");
    let connect = format!("ConnectTimeout={COLLECTION_CONNECT_TIMEOUT_SECONDS}");
    let Some(position) = tokens.iter().position(|token| *token == connect) else {
        panic!("ConnectTimeout must be passed as an option value: {tokens:?}");
    };
    assert_eq!(
        tokens.get(position.wrapping_sub(1)).map(String::as_str),
        Some("-o"),
        "ConnectTimeout must be an -o option value"
    );
    let last_shared = tokens
        .iter()
        .rposition(|token| token == "UserKnownHostsFile=/dev/null")
        .expect("the shared option is present");
    assert!(
        position > last_shared,
        "the collection timeout follows the shared options: {tokens:?}"
    );
}

#[test]
fn fetch_brackets_an_ipv6_host_in_the_remote_operand() {
    let runner = ScriptedRunner::new();
    runner.push_success();
    let syncer = Syncer::new(config(), runner.clone()).expect("config validates");
    let mut v6 = networking();
    v6.public_ip = "2001:db8::1".parse().expect("IPv6 address");
    let (_temp, destination) = temp_destination();

    syncer
        .fetch(&v6, "results", &destination)
        .expect("the scripted fetch succeeds");

    let invocation = runner
        .invocations()
        .into_iter()
        .next()
        .expect("rsync called");
    let args = string_args(&invocation.args);
    let terminator = args.iter().position(|arg| arg == "--").expect("-- present");
    assert_eq!(
        args.get(terminator + 1).map(String::as_str),
        Some("ubuntu@[2001:db8::1]:."),
        "an IPv6 host must be bracketed before the rsync path separator"
    );
}

#[test]
fn fetch_absolute_anchors_the_guest_path_below_the_destination() {
    let runner = ScriptedRunner::new();
    runner.push_success();
    let syncer = Syncer::new(config(), runner.clone()).expect("config validates");
    let (_temp, destination) = temp_destination();

    syncer
        .fetch_absolute(&networking(), "/tmp/mriya-collect-0.sha256", &destination)
        .expect("the scripted fetch succeeds");

    let invocation = runner
        .invocations()
        .into_iter()
        .next()
        .expect("rsync called");
    let args = string_args(&invocation.args);
    assert!(
        !args.iter().any(|arg| arg.starts_with("--files-from=")),
        "an absolute digest fetch must not use a files-from list: {args:?}"
    );
    assert!(
        !args.iter().any(|arg| arg == "--rsync-path"),
        "an absolute digest fetch needs no workspace guard: {args:?}"
    );
    let terminator = args.iter().position(|arg| arg == "--").expect("-- present");
    assert_eq!(
        args.get(terminator + 1).map(String::as_str),
        Some("ubuntu@127.0.0.1:/./tmp/mriya-collect-0.sha256"),
        "an absolute guest file mirrors below the destination via /./"
    );
}

#[test]
fn fetch_rejects_a_relative_local_destination_before_running_anything() {
    let runner = ScriptedRunner::new();
    let syncer = Syncer::new(config(), runner.clone()).expect("config validates");

    let error = syncer
        .fetch(&networking(), "results", Utf8Path::new("relative/dest"))
        .expect_err("a relative destination must be refused");

    assert!(
        matches!(error, SyncError::NonAbsoluteDestination { .. }),
        "expected NonAbsoluteDestination, got {error:?}"
    );
    assert!(
        runner.invocations().is_empty(),
        "no rsync call may run for a relative destination"
    );
}
