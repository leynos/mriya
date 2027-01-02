//! Regression tests for arm-target preparation failures.
//!
//! The per-arm target creation command tolerates a failed directory creation
//! inside the guest shell, but an SSH failure, a non-zero SSH exit, a wrapper
//! failure or a wrapper deadline stop must stop comparison preparation and
//! tear the instance down with the corresponding manifest status.

use mriya::RunStatus;
use rstest::rstest;

use super::{
    test_doubles::RecordingRunner,
    test_helpers::{
        COMPARE_NOW_UNIX,
        CompareContext,
        CompareOutcome,
        compare_context_result,
        run_comparison,
    },
};

/// How the per-arm target preparation call should fail.
#[derive(Clone, Copy, Debug)]
enum PreparationFailure {
    /// The SSH client cannot start.
    Spawn,
    /// The SSH client exits with this code.
    Exit(i32),
    /// The guest wrapper could not run the command.
    WrapperFailed,
    /// The guest wrapper stopped the command at the deadline.
    DeadlineExceeded,
}

impl PreparationFailure {
    /// Arms the failure on `runner`.
    fn arm(self, runner: &RecordingRunner) {
        match self {
            Self::Spawn => runner.fail_arm_targets_spawn(),
            Self::Exit(code) => runner.fail_arm_targets_exit(code),
            Self::WrapperFailed => runner.fail_arm_targets_wrapper(),
            Self::DeadlineExceeded => runner.expire_arm_targets_wrapper(),
        }
    }

    /// Reports whether the scenario needs a declared future lifetime.
    const fn needs_lifetime(self) -> bool {
        matches!(self, Self::WrapperFailed | Self::DeadlineExceeded)
    }
}

/// Configures cache routing and arms `failure` on the runner.
fn routed_context(failure: PreparationFailure) -> CompareContext {
    let mut context = compare_context_result().expect("the comparison fixture should build");
    context.sync_config.route_build_caches = true;
    if failure.needs_lifetime() {
        context.request.expires_at_unix_seconds = Some(COMPARE_NOW_UNIX + 3_600);
    }
    failure.arm(&context.runner);
    context
}

/// Returns the comparison's failure message.
fn failure_message(context: &CompareContext) -> &str {
    match context.outcome.as_ref() {
        Some(CompareOutcome::Failure(message)) => message,
        other => panic!("expected a failed comparison, got {other:?}"),
    }
}

/// Asserts preparation stopped before transfer or workload and tore down.
fn assert_stopped_cleanly(context: &CompareContext, expected: RunStatus) {
    let transferred = context
        .runner
        .invocations()
        .iter()
        .any(|invocation| invocation.program == "rsync");
    assert!(!transferred, "no arm transfer may run");
    assert_eq!(
        context.runner.workload_count(),
        0,
        "no workload may run after a preparation failure"
    );
    assert_eq!(context.backend.create_calls(), 1);
    assert_eq!(
        context.backend.destroy_calls(),
        1,
        "the instance must be destroyed after a preparation failure"
    );
    let manifest = context
        .manifest
        .as_ref()
        .expect("the comparison should record a manifest");
    assert_eq!(manifest.outcome.status, expected);
}

#[rstest]
#[case::spawn(
    PreparationFailure::Spawn,
    RunStatus::Failed,
    "simulated SSH spawn failure"
)]
#[case::ssh_exit(
    PreparationFailure::Exit(255),
    RunStatus::Failed,
    "exited with status 255"
)]
#[case::wrapper_failure(
    PreparationFailure::WrapperFailed,
    RunStatus::Failed,
    "wrapper could not prepare the arm targets"
)]
#[case::wrapper_expiry(
    PreparationFailure::DeadlineExceeded,
    RunStatus::Expired,
    "expired while preparing arm targets"
)]
fn arm_target_preparation_failures_stop_the_comparison(
    #[case] failure: PreparationFailure,
    #[case] expected_status: RunStatus,
    #[case] expected_fragment: &str,
) {
    let mut context = routed_context(failure);

    run_comparison(&mut context).expect("the comparison harness should run");

    let message = failure_message(&context);
    assert!(
        message.contains(expected_fragment),
        "the failure must be reported: {message}"
    );
    assert_stopped_cleanly(&context, expected_status);
}
