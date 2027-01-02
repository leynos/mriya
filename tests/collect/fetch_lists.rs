//! Tests for the filter rules, transfer failures and filesystem double.
//!
//! These tests verify the anchored include rules for difficult names, the
//! absence of temporary files on success and failure, the missing-destination
//! error, and that the filesystem double receives the production arguments
//! unchanged.

use std::{
    ffi::OsString,
    sync::{Arc, Mutex},
};

use camino::Utf8PathBuf;
use cap_std::{ambient_authority, fs_utf8::Dir};
use mriya::{
    sync::{CommandOutput, CommandRunner, SyncConfig, SyncError, Syncer},
    test_support::ScriptedRunner,
};
use rstest::rstest;
use tempfile::TempDir;

use super::{
    double::FsRunner,
    fetch_support::{config, destination_entries, networking, string_args, temp_destination},
};

#[test]
fn fetch_preserves_difficult_names_in_anchored_filter_rules() {
    let runner = ListCapturingRunner::default();
    let syncer = Syncer::new(config(), runner.clone()).expect("config validates");
    let (_temp, destination) = temp_destination();
    let name = "results with space/it's\ttab-line[1]*?";

    syncer
        .fetch(&networking(), name, &destination)
        .expect("the capturing fetch succeeds");

    let arguments = runner
        .arguments
        .lock()
        .expect("argument capture lock")
        .clone();
    let args = arguments.first().expect("one rsync argument vector");
    for rule in [
        "--include=/results with space",
        "--include=/results with space/it's\ttab-line\\[1\\]\\*\\?",
        "--include=/results with space/it's\ttab-line\\[1\\]\\*\\?/***",
        "--exclude=*",
    ] {
        assert!(
            args.iter().any(|arg| arg == rule),
            "expected `{rule}` in {args:?}"
        );
    }
    assert_eq!(
        destination_entries(&destination),
        Vec::<String>::new(),
        "no temporary list may remain in the destination"
    );
}

#[test]
fn fetch_keeps_a_lone_closing_bracket_literal_in_filter_rules() {
    let runner = ListCapturingRunner::default();
    let syncer = Syncer::new(config(), runner.clone()).expect("config validates");
    let (_temp, destination) = temp_destination();

    syncer
        .fetch(&networking(), "results]/file].txt", &destination)
        .expect("the capturing fetch succeeds");

    let arguments = runner
        .arguments
        .lock()
        .expect("argument capture lock")
        .clone();
    let args = arguments.first().expect("one rsync argument vector");
    for rule in [
        "--include=/results]",
        "--include=/results]/file].txt",
        "--include=/results]/file].txt/***",
        "--exclude=*",
    ] {
        assert!(
            args.iter().any(|arg| arg == rule),
            "expected `{rule}` in {args:?}"
        );
    }
}

#[test]
fn fetch_reports_a_missing_destination_before_running_rsync() {
    let runner = ScriptedRunner::new();
    let syncer = Syncer::new(config(), runner.clone()).expect("config validates");
    let temp = TempDir::new().expect("temp dir");
    let missing = Utf8PathBuf::from_path_buf(temp.path().to_path_buf())
        .expect("UTF-8 path")
        .join("missing");

    let error = syncer
        .fetch(&networking(), "results", &missing)
        .expect_err("a missing destination cannot receive files");

    assert!(
        matches!(error, SyncError::DestinationUnavailable { .. }),
        "expected DestinationUnavailable, got {error:?}"
    );
    assert!(
        runner.invocations().is_empty(),
        "no rsync call may run without an available destination"
    );
}

#[rstest]
#[case::non_zero_status(Some(23), "", "rsync: connection reset by peer\n", "23")]
#[case::missing_status(None, "", "killed by signal", "unknown")]
fn a_failed_transfer_status_is_a_command_failure(
    #[case] code: Option<i32>,
    #[case] stdout: &str,
    #[case] stderr: &str,
    #[case] expected_text: &str,
) {
    let runner = ScriptedRunner::new();
    runner.push_output(code, stdout, stderr);
    let syncer = Syncer::new(config(), runner.clone()).expect("config validates");
    let (_temp, destination) = temp_destination();

    let error = syncer
        .fetch(&networking(), "results", &destination)
        .expect_err("a non-zero rsync must fail");

    match error {
        SyncError::CommandFailure {
            program,
            status,
            status_text,
            stderr: actual_stderr,
        } => {
            assert_eq!(program, "rsync");
            assert_eq!(status, code);
            assert_eq!(status_text, expected_text);
            assert_eq!(actual_stderr, stderr);
        }
        other => panic!("expected CommandFailure, got {other:?}"),
    }
    assert_eq!(
        destination_entries(&destination),
        Vec::<String>::new(),
        "a failed transfer must leave no temporary file in the destination"
    );
}

/// A scripted runner that captures rsync argument vectors.
#[derive(Clone, Default)]
struct ListCapturingRunner {
    /// Recorded rsync argument vectors.
    arguments: CapturedArguments,
}

/// Captured rsync argument vectors, shared between clones.
type CapturedArguments = Arc<Mutex<Vec<Vec<String>>>>;

impl CommandRunner for ListCapturingRunner {
    fn run(&self, _program: &str, args: &[OsString]) -> Result<CommandOutput, SyncError> {
        self.arguments
            .lock()
            .expect("argument capture lock")
            .push(string_args(args));
        Ok(CommandOutput {
            code: Some(0),
            ..CommandOutput::default()
        })
    }

    fn run_captured(&self, program: &str, args: &[OsString]) -> Result<CommandOutput, SyncError> {
        self.run(program, args)
    }
}

#[test]
fn fetch_keeps_wildcards_literal_in_filters_and_escapes_the_workspace_operand() {
    let runner = ListCapturingRunner::default();
    let syncer = Syncer::new(
        SyncConfig {
            remote_path: String::from("/remote[1]"),
            ..config()
        },
        runner.clone(),
    )
    .expect("configuration with a wildcard workspace validates");
    let (_temp, destination) = temp_destination();

    syncer
        .fetch(&networking(), "results[1]", &destination)
        .expect("the capturing fetch succeeds");

    let arguments = runner
        .arguments
        .lock()
        .expect("argument capture lock")
        .clone();
    let args = arguments.first().expect("one rsync argument vector");
    for rule in [
        "--include=/results\\[1\\]",
        "--include=/results\\[1\\]/***",
        "--exclude=*",
    ] {
        assert!(
            args.iter().any(|arg| arg == rule),
            "expected literal escaped rule `{rule}` in {args:?}"
        );
    }
    let terminator = args.iter().position(|arg| arg == "--").expect("-- present");
    assert_eq!(
        args.get(terminator + 1).map(String::as_str),
        Some("ubuntu@127.0.0.1:."),
        "the guarded workspace source is a dot"
    );
    let rsync_path = args
        .iter()
        .position(|arg| arg == "--rsync-path")
        .and_then(|index| args.get(index + 1))
        .expect("--rsync-path guard is present");
    assert!(
        rsync_path.ends_with(" mriya '/remote[1]'")
            && rsync_path.contains("root=$1; shift;")
            && rsync_path.contains("[ -L \"$root\" ]")
            && rsync_path.contains("-ef /proc/self/fd/9")
            && rsync_path.contains("declared_path="),
        "the guard must escape and check the wildcard root literally: {rsync_path}"
    );
    assert_eq!(
        destination_entries(&destination),
        Vec::<String>::new(),
        "no temporary list may remain after the fetch"
    );
}

#[test]
fn the_filesystem_double_receives_the_real_arguments() {
    let runner = FsRunner::new("/remote").expect("double creates");
    runner
        .write_file("results/a.txt", b"hello")
        .expect("file writes");
    let syncer = Syncer::new(config(), runner.clone()).expect("config validates");
    let (_temp, destination) = temp_destination();

    syncer
        .fetch(&networking(), "results", &destination)
        .expect("the double copy succeeds");

    assert_eq!(runner.rsync_calls(), 1);
    assert_eq!(
        destination_entries(&destination),
        vec![String::from("results")],
        "only the declared directory may remain after the list is removed"
    );
    let dest_dir =
        Dir::open_ambient_dir(&destination, ambient_authority()).expect("destination opens");
    assert_eq!(
        dest_dir.read("results/a.txt").expect("copied file reads"),
        b"hello"
    );
}
