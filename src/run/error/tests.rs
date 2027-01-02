//! Unit tests for composing the structured failure messages.

use std::time::Duration;

use rstest::rstest;

use super::*;
use crate::{cleanup::CleanupFailure, sync::RemoteCommandOutput};

#[derive(Debug, thiserror::Error)]
#[error("backend said no")]
struct Backend;

fn output(code: Option<i32>) -> RemoteCommandOutput {
    RemoteCommandOutput {
        exit_code: code,
        stdout: String::new(),
        stderr: String::new(),
    }
}

#[rstest]
fn cleanup_failure_renders_every_part() {
    let mut cleanup = CleanupFailure::new();
    cleanup.add_cause("backend said no");
    let failure: RunCleanupFailure<Backend> = RunCleanupFailure {
        primary: Some(Box::new(RunError::provision(Backend))),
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
        primary: Some(Box::new(RunError::provision(Backend))),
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

#[rstest]
fn a_teardown_note_is_kept_for_a_provisioning_failure() {
    let note = String::from("teardown also failed: denied");
    let error: RunError<Backend> = RunError::provision(Backend).with_teardown_note(Some(&note));
    let RunError::Provision { message, .. } = &error else {
        panic!("expected a provisioning failure, got {error:?}");
    };
    assert!(
        message.contains("backend said no") && message.contains(&note),
        "{message}"
    );
    assert!(
        std::error::Error::source(&error).is_some(),
        "the typed backend source must stay reachable"
    );
}

#[rstest]
fn teardown_cleanup_and_cancellation_failures_keep_their_diagnostic() {
    let note = String::from("teardown also failed: denied");
    let teardown: RunError<Backend> = RunError::Teardown {
        completed: None,
        source: Box::new(Backend),
        warnings: Vec::new(),
    };
    let before = teardown.to_string();
    assert_eq!(teardown.with_teardown_note(Some(&note)).to_string(), before);
}

#[rstest]
fn warnings_and_completion_descriptions_render_their_status() {
    let other: RunWarning = String::from("from string").into();
    assert_eq!(other, RunWarning::Other(String::from("from string")));

    let stderr = super::describe_completion(None);
    assert!(stderr.is_empty(), "{stderr:?}");
    let completed = crate::run::ObservedRun {
        output: output(Some(7)),
        pre_stdout: None,
        post_stdout: None,
    };
    let rendered = super::describe_completion(Some(&completed));
    assert!(rendered.contains("status 7"), "{rendered}");
    let terminated = crate::run::ObservedRun {
        output: output(None),
        pre_stdout: None,
        post_stdout: None,
    };
    let rendered_terminated = super::describe_completion(Some(&terminated));
    assert!(
        rendered_terminated.contains("without an exit status"),
        "{rendered_terminated}"
    );
}

#[rstest]
fn retained_teardown_reports_its_reason_and_is_not_transport() {
    let error: RunError<Backend> = RunError::TeardownRetained {
        message: String::from("cache detach failed"),
        completed: Some(Box::new(crate::run::ObservedRun {
            output: output(Some(9)),
            pre_stdout: None,
            post_stdout: None,
        })),
        reason: Some(crate::run_control::StopReason::TimedOut),
    };

    assert_eq!(
        error.stop_reason(),
        Some(crate::run_control::StopReason::TimedOut)
    );
    assert_eq!(error.exit_code(), Some(9));
    assert!(
        error
            .completed_run()
            .is_some_and(|run| run.output.exit_code == Some(9))
    );
    assert!(!error.is_transport());
    let noted = error.with_teardown_note(Some(&String::from("teardown denied")));
    assert!(noted.to_string().contains("cache detach failed"), "{noted}");
    assert!(
        noted.to_string().contains("teardown denied"),
        "the note must append to the retained message: {noted}"
    );
}

#[rstest]
fn a_cleanup_wrapper_propagates_transport_and_note_behaviour() {
    let transport: RunError<Backend> = RunError::Transport {
        message: String::from("ssh lost"),
        source: SyncError::MissingSource {
            path: crate::sync::Utf8PathBuf::from("/missing"),
        },
    };
    let wrapped: RunError<Backend> = RunError::Cleanup {
        failure: Box::new(RunCleanupFailure {
            primary: Some(Box::new(transport)),
            output: None,
            cleanup: None,
            cleanup_verified: true,
            recovery: None,
            interrupted: false,
            signal: None,
            warnings: Vec::new(),
        }),
    };
    assert!(wrapped.is_transport());
    assert_eq!(wrapped.stop_reason(), None);
    let original = wrapped.to_string();
    assert_eq!(wrapped.with_teardown_note(None).to_string(), original);

    let stopped: RunError<Backend> = RunError::Stopped {
        reason: crate::run_control::StopReason::Interrupted,
        message: String::from("stopped"),
    };
    let noted = stopped
        .with_teardown_note(Some(&String::from("teardown failed")))
        .to_string();
    assert!(noted.contains("stopped"), "{noted}");
    assert!(noted.contains("teardown failed"), "{noted}");
}

#[rstest]
fn adding_a_teardown_note_preserves_each_variant() {
    let note = String::from("teardown denied");
    let sync = SyncError::MissingSource {
        path: crate::sync::Utf8PathBuf::from("/missing"),
    };
    let readiness =
        AccessReadinessFailure::new(1, Duration::from_millis(5), "authentication failed");
    let cases: Vec<RunError<Backend>> = vec![
        RunError::Transport {
            message: String::from("transport"),
            source: sync.clone(),
        },
        RunError::Wait {
            message: String::from("wait"),
            source: Backend,
        },
        RunError::SshReadiness {
            message: String::from("readiness"),
            source: readiness,
        },
        RunError::BootstrapTimeout {
            message: String::from("bootstrap"),
        },
        RunError::Provisioning {
            message: String::from("provisioning"),
            source: sync.clone(),
        },
        RunError::ProvisioningTimeout {
            message: String::from("provisioning timeout"),
        },
        RunError::Sync {
            message: String::from("sync"),
            source: sync.clone(),
        },
        RunError::Mount {
            message: String::from("mount"),
            source: sync.clone(),
        },
        RunError::CacheMount {
            message: String::from("cache mount"),
        },
        RunError::Remote {
            message: String::from("remote"),
            source: sync,
        },
    ];
    for error in cases {
        let rendered = error.with_teardown_note(Some(&note)).to_string();
        assert!(rendered.contains(&note), "{rendered}");
        assert!(rendered.contains("teardown denied"), "{rendered}");
    }
}
