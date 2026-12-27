//! Unit tests for composing the structured failure messages.

use rstest::rstest;

use super::*;
use crate::{cleanup::CleanupFailure, sync::WrapperOutcome};

#[derive(Debug, thiserror::Error)]
#[error("backend said no")]
struct Backend;

fn output(code: Option<i32>) -> RemoteCommandOutput {
    RemoteCommandOutput {
        exit_code: code,
        stdout: String::new(),
        stderr: String::new(),
        wrapper: WrapperOutcome::WorkloadFinished,
    }
}

#[rstest]
fn cleanup_failure_renders_every_part() {
    let mut cleanup = CleanupFailure::new();
    cleanup.add_cause("backend said no");
    let failure: RunCleanupFailure<Backend> = RunCleanupFailure {
        primary: Some(Box::new(RunError::Provision(Backend))),
        output: Some(output(Some(7))),
        cleanup: Some(cleanup),
        cleanup_verified: false,
        recovery: Some(crate::ownership::RecoveryHint::journal_kept(
            crate::ownership::JournalRef::parse("/var/state/mriya/runs/a.json")
                .expect("the test reference is non-blank"),
        )),
        interrupted: false,
        signal: None,
        warnings: Vec::new(),
    };
    let rendered = failure.to_string();
    assert!(
        rendered.starts_with("cleanup failed: backend said no"),
        "{rendered}"
    );
    assert!(
        !rendered.contains("cleanup failed: cleanup failed:"),
        "the cleanup failure prefix must appear once: {rendered}"
    );
    assert!(
        rendered.contains("after: failed to create instance"),
        "{rendered}"
    );
    assert!(
        rendered.contains("remote command exited with status 7"),
        "{rendered}"
    );
    assert!(
        rendered.contains(
            "run `mriya recover` to finish cleanup recorded in /var/state/mriya/runs/a.json"
        ),
        "a kept journal must carry the replay instruction: {rendered}"
    );
    assert!(
        rendered.contains("cleanup failed: backend said no"),
        "the primary error must survive the instruction: {rendered}"
    );
    assert!(
        rendered.contains("remote command exited with status 7"),
        "the completed output must survive the instruction: {rendered}"
    );
}

#[rstest]
fn an_interrupted_cleanup_names_recover() {
    let failure: RunCleanupFailure<Backend> = RunCleanupFailure {
        primary: None,
        output: None,
        cleanup: None,
        cleanup_verified: false,
        recovery: Some(crate::ownership::RecoveryHint::journal_kept(
            crate::ownership::JournalRef::parse("/tmp/journal.json")
                .expect("the test reference is non-blank"),
        )),
        interrupted: true,
        signal: None,
        warnings: Vec::new(),
    };

    let rendered = failure.to_string();
    assert!(rendered.contains("second signal"), "{rendered}");
    assert!(rendered.contains("mriya recover"), "{rendered}");
}

#[rstest]
fn a_verified_cleanup_reads_as_success_of_that_step() {
    let failure: RunCleanupFailure<Backend> = RunCleanupFailure {
        primary: Some(Box::new(RunError::Provision(Backend))),
        output: None,
        cleanup: None,
        cleanup_verified: true,
        recovery: None,
        interrupted: false,
        signal: None,
        warnings: vec![RunWarning::Other(String::from("preserved volume vol-1"))],
    };

    let rendered = failure.to_string();
    assert!(
        rendered.contains(
            "failed to create instance: backend said no; cleanup verified every postcondition"
        ),
        "{rendered}"
    );
    assert!(
        rendered.contains("note: preserved volume vol-1"),
        "{rendered}"
    );
}
