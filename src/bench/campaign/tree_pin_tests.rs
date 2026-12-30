//! Tests for the git command helper's failure reporting.

use camino::Utf8PathBuf;

use super::{super::ids::GitArguments, git_output_with_input};
use crate::bench::campaign::test_repository::git;

#[test]
fn a_failing_git_command_with_stdin_reports_its_status() {
    let temporary = tempfile::tempdir().expect("a temporary directory");
    let directory = Utf8PathBuf::from_path_buf(temporary.path().to_path_buf())
        .expect("the temporary path is UTF-8");

    let error = git_output_with_input(
        &directory,
        &GitArguments(&["rev-parse", "--verify", "refs/heads/no-such-branch"]),
        "",
    )
    .expect_err("git must fail on a missing ref");

    assert!(error.contains("git rev-parse --verify"), "{error}");
    assert!(error.contains("failed"), "{error}");
}

/// Submitting more paths than both pipes can hold must complete without
/// deadlocking, yielding exactly one hash per submitted path.
#[test]
fn large_stdin_and_output_complete_without_deadlocking() {
    use std::{sync::mpsc, thread, time::Duration};

    let temporary = tempfile::tempdir().expect("a temporary directory");
    let directory = Utf8PathBuf::from_path_buf(temporary.path().to_path_buf())
        .expect("the temporary path is UTF-8");
    let directory_handle =
        cap_std::fs_utf8::Dir::open_ambient_dir(&directory, cap_std::ambient_authority())
            .expect("the temporary directory opens");
    directory_handle
        .write("large-tree.txt", "content")
        .expect("the file writes");
    git(&directory, &["init", "-q"]).expect("git init must succeed");

    // Each 14-byte path produces 41 bytes of hash output, so 6,000 paths
    // comfortably exceed the 64 KiB capacity of both pipes.
    let submissions = 6_000;
    let input = "large-tree.txt\n".repeat(submissions);
    assert!(input.len() > 64 * 1024, "input must exceed pipe capacity");
    assert!(
        submissions * 41 > 64 * 1024,
        "hash output must exceed pipe capacity"
    );
    let directory_for_worker = directory.clone();
    let (sender, receiver) = mpsc::channel();
    let worker = thread::spawn(move || {
        let result = git_output_with_input(
            &directory_for_worker,
            &GitArguments(&["hash-object", "--stdin-paths"]),
            &input,
        );
        let _sent = sender.send(result);
    });

    let output = match receiver.recv_timeout(Duration::from_secs(10)) {
        Ok(Ok(output)) => output,
        Ok(Err(error)) => panic!("git hash-object failed: {error}"),
        Err(recv_error) => {
            panic!("git hash-object deadlocked on large stdin and output: {recv_error}")
        }
    };
    worker.join().expect("the worker thread should finish");
    let lines: Vec<&str> = output.lines().collect();
    assert_eq!(
        lines.len(),
        submissions,
        "each submitted path must produce one hash"
    );
    for line in lines {
        assert!(
            line.len() == 40 && line.bytes().all(|byte| byte.is_ascii_hexdigit()),
            "unexpected hash line: {line:?}"
        );
    }
}
