//! Tests for the files-from list, transfer failures and filesystem double.
//!
//! These tests verify the NUL-delimited list contents, cleanup on success and
//! failure, the missing-destination error, and that the filesystem double
//! receives the production arguments unchanged.

use std::{
    ffi::OsString,
    io::Read as _,
    sync::{Arc, Mutex},
};

use camino::{Utf8Path, Utf8PathBuf};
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
fn fetch_preserves_difficult_names_in_the_files_from_list() {
    let runner = ListCapturingRunner::default();
    let syncer = Syncer::new(config(), runner.clone()).expect("config validates");
    let (_temp, destination) = temp_destination();
    let name = "results with space/it's\ttab-\nline[1]*?";

    syncer
        .fetch(&networking(), name, &destination)
        .expect("the capturing fetch succeeds");

    let lists = runner.lists.lock().expect("list capture lock").clone();
    let (_, bytes) = lists.first().expect("one captured files-from list");
    assert_eq!(
        bytes,
        format!("{name}\0").as_bytes(),
        "a difficult declared path must be stored verbatim in the NUL-delimited list"
    );
    assert_eq!(
        destination_entries(&destination),
        Vec::<String>::new(),
        "the list must be removed after the fetch"
    );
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
        .expect_err("a missing destination cannot hold the files-from list");

    assert!(
        matches!(error, SyncError::FilesFromUnavailable { .. }),
        "expected FilesFromUnavailable, got {error:?}"
    );
    assert!(
        runner.invocations().is_empty(),
        "no rsync call may run without a files-from list"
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
        "a failed transfer must still remove its temporary files-from list"
    );
}

/// A scripted runner that captures the temporary files-from list contents.
#[derive(Clone, Default)]
struct ListCapturingRunner {
    /// Recorded `(basename, bytes)` for each list seen.
    lists: CapturedLists,
    /// Recorded rsync argument vectors.
    arguments: CapturedArguments,
}

/// Captured files-from list contents and arguments, shared between clones.
type CapturedLists = Arc<Mutex<Vec<(String, Vec<u8>)>>>;

/// Captured rsync argument vectors, shared between clones.
type CapturedArguments = Arc<Mutex<Vec<Vec<String>>>>;

impl CommandRunner for ListCapturingRunner {
    fn run(&self, _program: &str, args: &[OsString]) -> Result<CommandOutput, SyncError> {
        let rendered = string_args(args);
        for argument in &rendered {
            let Some(path) = argument.strip_prefix("--files-from=") else {
                continue;
            };
            let mut file = cap_std::fs_utf8::File::open_ambient(path, ambient_authority())
                .map_err(|error| SyncError::Spawn {
                    program: String::from("list-capture"),
                    message: error.to_string(),
                })?;
            let mut bytes = Vec::new();
            file.read_to_end(&mut bytes)
                .map_err(|error| SyncError::Spawn {
                    program: String::from("list-capture"),
                    message: error.to_string(),
                })?;
            let name = Utf8Path::new(path)
                .file_name()
                .unwrap_or_default()
                .to_owned();
            self.lists
                .lock()
                .expect("list capture lock")
                .push((name, bytes));
        }
        self.arguments
            .lock()
            .expect("argument capture lock")
            .push(rendered);
        Ok(CommandOutput {
            code: Some(0),
            ..CommandOutput::default()
        })
    }
}

#[test]
fn fetch_keeps_wildcards_literal_in_the_files_from_list_and_escapes_the_workspace_operand() {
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

    let lists = runner.lists.lock().expect("list capture lock").clone();
    let (name, bytes) = lists.first().expect("one captured files-from list");
    assert!(
        name.starts_with(".mriya-files-from-"),
        "unexpected list name: {name}"
    );
    assert_eq!(
        bytes, b"results[1]\0",
        "the declared path must be stored literally in the NUL-delimited list"
    );
    let arguments = runner
        .arguments
        .lock()
        .expect("argument capture lock")
        .clone();
    let args = arguments.first().expect("one rsync argument vector");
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
            && rsync_path.contains("-ef /proc/self/fd/9"),
        "the guard must escape and check the wildcard root literally: {rsync_path}"
    );
    assert_eq!(
        destination_entries(&destination),
        Vec::<String>::new(),
        "the list must be removed after the fetch"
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
