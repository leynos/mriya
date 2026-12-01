//! Deadline-focused tests for the authenticated SSH readiness gate.

use std::{
    ffi::OsString,
    time::{Duration, Instant},
};

use rstest::rstest;

use super::{
    super::fixtures::{base_config, networking},
    SHORT_POLICY,
    syncer,
};
use crate::{backend::InstanceNetworking, sync::*, test_support::ScriptedRunner};

/// A runner deadline that stops a probe early reports the elapsed time, not
/// the full policy budget.
#[rstest]
#[tokio::test(start_paused = true)]
async fn an_early_runner_deadline_reports_the_elapsed_time(
    base_config: SyncConfig,
    networking: InstanceNetworking,
) {
    let runner = ScriptedRunner::new();
    runner.push_error(SyncError::DeadlineExceeded {
        program: String::from("ssh"),
        stop_note: String::new(),
    });
    let syncer = syncer(base_config, &runner).expect("config should validate");
    let policy = SshReadinessPolicy::new(Duration::from_millis(1), Duration::from_secs(300));

    let err = syncer
        .wait_for_authenticated_ssh(&networking, policy)
        .await
        .expect_err("the runner stopped the only probe");

    match &err {
        SshReadinessError::Timeout(timeout) => {
            assert!(
                timeout.elapsed < Duration::from_secs(1),
                "the elapsed time must reflect the early stop, got {:?}",
                timeout.elapsed
            );
            assert_eq!(timeout.timeout, Duration::from_secs(300));
        }
        other @ SshReadinessError::Command { .. } => {
            panic!("expected a timeout, got {other:?}")
        }
    }
    let rendered = err.to_string();
    assert!(
        rendered.contains("ran for"),
        "the message must report the elapsed time: {rendered}"
    );
}

/// A runner that ignores the deadline and reports success after the budget.
#[derive(Clone, Debug, Default)]
struct LateSuccessRunner;

impl CommandRunner for LateSuccessRunner {
    fn run(&self, _program: &str, _args: &[OsString]) -> Result<CommandOutput, SyncError> {
        // The default `run_until` calls this method, so sleeping past the
        // gate's budget models a runner that honours no per-call deadline and
        // then reports success outside it.
        std::thread::sleep(Duration::from_millis(50));
        Ok(CommandOutput {
            code: Some(0),
            stdout: String::new(),
            stderr: String::new(),
        })
    }
}

/// A success returned after the gate deadline is not accepted as readiness.
#[rstest]
#[tokio::test]
async fn a_success_returned_after_the_deadline_is_not_acceptance(
    base_config: SyncConfig,
    networking: InstanceNetworking,
) {
    let syncer = Syncer::new(base_config, LateSuccessRunner).expect("config should validate");
    let policy = SshReadinessPolicy::new(Duration::from_millis(1), Duration::from_millis(20));

    let err = syncer
        .wait_for_authenticated_ssh(&networking, policy)
        .await
        .expect_err("a success observed after the deadline must not be accepted");

    match &err {
        SshReadinessError::Timeout(timeout) => {
            assert_eq!(timeout.attempts, 1, "the late success ends the gate");
            assert!(
                timeout.elapsed >= Duration::from_millis(50),
                "the elapsed time must show the overrun: {:?}",
                timeout.elapsed
            );
        }
        other @ SshReadinessError::Command { .. } => {
            panic!("expected a timeout, got {other:?}")
        }
    }
}

/// A runner that could not stop its probe group reports that warning.
#[rstest]
#[tokio::test(start_paused = true)]
async fn a_cleanup_warning_is_reported_in_the_timeout(
    base_config: SyncConfig,
    networking: InstanceNetworking,
) {
    let runner = ScriptedRunner::new();
    runner.push_error(SyncError::DeadlineExceeded {
        program: String::from("ssh"),
        stop_note: String::from(" (could not stop the process group: missing)"),
    });
    let syncer = syncer(base_config, &runner).expect("config should validate");

    let err = syncer
        .wait_for_authenticated_ssh(&networking, SHORT_POLICY)
        .await
        .expect_err("the runner stopped the only probe");

    match &err {
        SshReadinessError::Timeout(timeout) => {
            assert!(
                timeout
                    .cleanup_warning
                    .contains("could not stop the process group"),
                "the cleanup warning must survive the timeout: {:?}",
                timeout.cleanup_warning
            );
            assert_eq!(
                timeout.last_probe, "no completed probe",
                "the warning must stay separate from the last probe"
            );
        }
        other @ SshReadinessError::Command { .. } => {
            panic!("expected a timeout, got {other:?}")
        }
    }
    assert!(
        err.to_string().contains("could not stop the process group"),
        "the rendered diagnostic must include the warning: {err}"
    );
}

/// No attempt starts once the overall deadline has passed.
#[rstest]
#[tokio::test(start_paused = true)]
async fn starts_no_attempt_after_the_deadline_has_passed(
    base_config: SyncConfig,
    networking: InstanceNetworking,
) {
    let runner = ScriptedRunner::new();
    runner.push_exit_code(255);
    runner.push_exit_code(255);
    let syncer = syncer(base_config, &runner).expect("config should validate");
    let policy = SshReadinessPolicy::new(Duration::from_secs(5), Duration::from_millis(10));

    let err = syncer
        .wait_for_authenticated_ssh(&networking, policy)
        .await
        .expect_err("the budget cannot cover a second interval");

    assert!(
        matches!(err, SshReadinessError::Timeout(_)),
        "expected a timeout, got {err:?}"
    );
    assert_eq!(
        runner.invocations().len(),
        1,
        "a probe must not start after the deadline"
    );
}

/// Each attempt's deadline stays inside the gate's own budget.
#[rstest]
#[tokio::test(start_paused = true)]
async fn bounds_each_attempt_by_the_remaining_budget(
    base_config: SyncConfig,
    networking: InstanceNetworking,
) {
    let runner = ScriptedRunner::new();
    runner.push_exit_code(255);
    runner.push_exit_code(255);
    runner.push_success();
    let syncer = syncer(base_config, &runner).expect("config should validate");
    let policy = SshReadinessPolicy::new(Duration::from_millis(1), Duration::from_millis(50));
    let started = Instant::now();

    syncer
        .wait_for_authenticated_ssh(&networking, policy)
        .await
        .expect("the third probe should authenticate");

    let deadlines = runner.deadlines();
    assert_eq!(deadlines.len(), 3, "every attempt records its own bound");
    // The gate's absolute bound. The quarter-second tolerance covers the real
    // time spent entering the async call and resolving the identity, which the
    // paused clock does not advance; a runner given a one-second deadline
    // instead of the 50 ms budget still fails this assertion.
    let bound = started + policy.timeout() + Duration::from_millis(250);
    for deadline in deadlines {
        assert!(
            deadline <= bound,
            "an attempt deadline must stay inside the gate's budget"
        );
    }
}
