//! Teardown-focused benchmark observations.
//!
//! A teardown failure is an outcome the benchmark still has to report without
//! losing what the workload measured. These tests drive the real orchestrator
//! through the scripted backend so they assert the phases and the error the
//! caller actually receives.

use super::*;

#[test]
fn a_teardown_failure_keeps_the_workload_status_visible() {
    let fixture = fixture().expect("a fixture");
    // The workload exits 7; its teardown then fails.
    let (result, observer) = run_once(
        &fixture,
        ScriptedBackend {
            fail_teardown: true,
        },
        [0, 0, 7],
        None,
    )
    .expect("the run fixture should build");

    let error = result.expect_err("the teardown failure must surface");
    assert!(
        matches!(error, mriya::RunError::Teardown { .. }),
        "a completed run with a failed teardown is a teardown error: {error}"
    );
    assert_eq!(
        error.exit_code(),
        Some(7),
        "the remote status must survive the teardown failure"
    );
    assert!(
        error
            .to_string()
            .contains("(remote command exited with status 7)"),
        "the display must report the preserved status: {error}"
    );
    assert_eq!(
        finished_phases(&observer)
            .into_iter()
            .filter(|(phase, _)| *phase == PhaseKind::Teardown)
            .count(),
        1,
        "the teardown is reported exactly once"
    );
}

#[test]
fn a_post_hook_failure_with_a_failed_teardown_preserves_the_primary_error() {
    let fixture = fixture().expect("a fixture");
    // The readiness probe, rsync and workload succeed; the post-hook exits 1.
    let syncer =
        Syncer::new(fixture.config.clone(), ScriptedRunner::new([0, 0, 0, 1])).expect("a syncer");
    let observer = Arc::new(RecordingObserver::default());
    let orchestrator = RunOrchestrator::new(
        ScriptedBackend {
            fail_teardown: true,
        },
        syncer,
    )
    .with_observer(Box::new(SharedObserver(Arc::clone(&observer))))
    .with_post_workload_command("probe");

    let runtime = tokio::runtime::Runtime::new().expect("a runtime");
    let request = request(None).expect("a valid instance request");
    let error = runtime
        .block_on(async {
            orchestrator
                .execute(&request, &fixture.source, "cargo test")
                .await
        })
        .expect_err("the post-hook failure must surface");

    assert!(
        matches!(error, mriya::RunError::Remote { .. }),
        "the post-hook's own error must remain the primary failure: {error}"
    );
    let rendered = error.to_string();
    for expected in [
        "remote command failed to start",
        "teardown also failed: scripted teardown failure",
    ] {
        assert!(
            rendered.contains(expected),
            "the failure must include '{expected}': {rendered}"
        );
    }

    let finished = finished_phases(&observer);
    assert_eq!(
        finished,
        vec![
            (PhaseKind::Allocate, true),
            (PhaseKind::Bootstrap, true),
            (PhaseKind::Sync, true),
            (PhaseKind::RemoteExecution, true),
            (PhaseKind::Teardown, false),
        ],
        "the failed post-hook must be followed only by one failed teardown"
    );
}

#[test]
fn mount_and_teardown_failures_explain_themselves() {
    let sync = SyncError::Spawn {
        program: String::from("ssh"),
        message: String::from("denied"),
    };
    let message = sync.to_string();
    let mount: mriya::RunError<ScriptedError> = mriya::RunError::Mount {
        message,
        source: sync,
    };
    assert_eq!(
        mount.to_string(),
        "cache volume mount failed: failed to spawn ssh: denied",
        "a mount invocation failure must not be described as a sync failure"
    );

    let completed = mriya::ObservedRun {
        output: mriya::RemoteCommandOutput {
            exit_code: Some(7),
            stdout: String::new(),
            stderr: String::new(),
        },
        pre_stdout: None,
        post_stdout: None,
    };
    let teardown = mriya::RunError::Teardown {
        completed: Some(Box::new(completed)),
        source: ScriptedError::Teardown,
    };
    assert_eq!(
        teardown.to_string(),
        concat!(
            "failed to destroy instance: scripted teardown failure",
            " (remote command exited with status 7)"
        ),
        "a teardown failure must name both the teardown and the preserved status"
    );
}
