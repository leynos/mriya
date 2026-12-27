//! Exit-status tests for the CLI entry points.

use mriya::{
    CleanupFailure,
    InitCancelState,
    InitCancellation,
    RunCancellation,
    RunCleanupFailure,
    RunError,
    ScalewayBackendError,
    Signal,
    SyncError,
    init::InitRecovery,
    run_control::StopReason,
};
use rstest::rstest;

use super::*;

/// A cleanup failure that makes a cancellation report incomplete teardown.
fn failed_cleanup() -> Box<RunCleanupFailure<ScalewayBackendError>> {
    Box::new(RunCleanupFailure {
        primary: None,
        output: None,
        cleanup: None,
        cleanup_verified: false,
        recovery: None,
        interrupted: true,
        signal: Some(Signal::Interrupt),
        warnings: Vec::new(),
    })
}

/// A cancelled run carrying an optional cleanup failure.
fn cancelled_run(
    signal: Signal,
    cleanup: Option<Box<RunCleanupFailure<ScalewayBackendError>>>,
) -> RunError<ScalewayBackendError> {
    RunError::Cancelled(Box::new(RunCancellation {
        signal,
        cleanup,
        recovery: None,
        warnings: Vec::new(),
    }))
}

/// A cancelled init carrying an optional cleanup failure.
fn cancelled_init(
    signal: Signal,
    cleanup: Option<Box<CleanupFailure>>,
) -> InitError<ScalewayBackendError> {
    InitError::Cancelled {
        message: Box::new(InitCancellation::AfterCleanup {
            signal,
            state: InitCancelState::CleanedUp {
                journal_kept: false,
            },
            retained: InitRecovery::RetainedBecauseFormatted {
                volume_ids: Vec::new(),
            },
            warnings: Vec::new(),
        }),
        signal,
        cleanup,
        recovery: None,
    }
}

#[rstest]
#[case::run_sigint_clean(CliError::Run { error: Box::new(cancelled_run(Signal::Interrupt, None)) }, 130)]
#[case::run_sigterm_clean(CliError::Run { error: Box::new(cancelled_run(Signal::Terminate, None)) }, 143)]
#[case::run_failed_cleanup(
    CliError::Run {
        error: Box::new(cancelled_run(Signal::Interrupt, Some(failed_cleanup()))),
    },
    1
)]
#[case::init_sigint_clean(CliError::Init(Box::new(cancelled_init(Signal::Interrupt, None))), 130)]
#[case::init_sigterm_clean(CliError::Init(Box::new(cancelled_init(Signal::Terminate, None))), 143)]
#[case::init_failed_cleanup(
    CliError::Init(Box::new(cancelled_init(
        Signal::Interrupt,
        Some(Box::new(CleanupFailure::new())),
    ))),
    1
)]
#[case::other_failure(CliError::MissingExitCode, 1)]
fn exit_code_for_reports_cancellation_and_failure(#[case] error: CliError, #[case] expected: i32) {
    assert_eq!(exit_code_for(&error), expected);
}

#[rstest]
#[case::interrupt(cancelled_run(Signal::Interrupt, None), 130)]
#[case::terminate(cancelled_run(Signal::Terminate, None), 143)]
#[case::failed_cleanup(cancelled_run(Signal::Terminate, Some(failed_cleanup())), 1)]
#[case::other_failure(
    RunError::ProvisioningTimeout {
        message: String::from("late"),
    },
    1
)]
fn run_exit_code_reports_only_a_clean_cancellation(
    #[case] error: RunError<ScalewayBackendError>,
    #[case] expected: i32,
) {
    assert_eq!(run_exit_code(&error), expected);
}

/// Builds a controlled stop failure.
fn stopped(reason: StopReason) -> RunError<ScalewayBackendError> {
    RunError::Stopped {
        reason,
        message: String::from("stopped"),
    }
}

/// Builds an unverified workload transport failure.
fn transport_failure() -> RunError<ScalewayBackendError> {
    RunError::Transport {
        message: String::from("completion record missing"),
        source: SyncError::Transport {
            message: String::from("completion record missing"),
        },
    }
}

/// Wraps `primary` in a cleanup failure so the precedence stays visible.
fn with_failed_cleanup(primary: RunError<ScalewayBackendError>) -> RunError<ScalewayBackendError> {
    RunError::Cleanup {
        failure: Box::new(RunCleanupFailure {
            primary: Some(Box::new(primary)),
            output: None,
            cleanup: Some(CleanupFailure::new()),
            cleanup_verified: false,
            recovery: None,
            interrupted: false,
            signal: None,
            warnings: Vec::new(),
        }),
    }
}

#[rstest]
#[case::sigint(stopped(StopReason::Interrupted), 130)]
#[case::sigterm(stopped(StopReason::Terminated), 143)]
#[case::timeout(stopped(StopReason::TimedOut), 124)]
#[case::transport(transport_failure(), 255)]
#[case::stopped_with_residual(stopped_cleanup(StopReason::Interrupted), 130)]
#[case::transport_with_residual(transport_cleanup(), 255)]
fn run_exit_code_keeps_infrastructure_statuses(
    #[case] error: RunError<ScalewayBackendError>,
    #[case] expected: i32,
) {
    assert_eq!(run_exit_code(&error), expected);
}

/// A stopped run whose cleanup reported residual resources.
fn stopped_cleanup(reason: StopReason) -> RunError<ScalewayBackendError> {
    with_failed_cleanup(stopped(reason))
}

/// A transport failure whose cleanup also reported residual resources.
fn transport_cleanup() -> RunError<ScalewayBackendError> {
    with_failed_cleanup(transport_failure())
}

#[rstest]
#[case::interrupt(cancelled_init(Signal::Interrupt, None), 130)]
#[case::terminate(cancelled_init(Signal::Terminate, None), 143)]
#[case::failed_cleanup(
    cancelled_init(Signal::Interrupt, Some(Box::new(CleanupFailure::new()))),
    1
)]
#[case::other_failure(InitError::Ledger(String::from("ledger failed")), 1)]
fn init_exit_code_reports_only_a_clean_cancellation(
    #[case] error: InitError<ScalewayBackendError>,
    #[case] expected: i32,
) {
    assert_eq!(init_exit_code(&error), expected);
}

/// Builds a teardown failure that completed a workload with `exit_code`.
fn teardown_failure_with_status(exit_code: Option<i32>) -> RunError<ScalewayBackendError> {
    RunError::Teardown {
        completed: Some(Box::new(mriya::ObservedRun {
            output: mriya::RemoteCommandOutput {
                exit_code,
                stdout: String::new(),
                stderr: String::new(),
            },
            pre_stdout: None,
            post_stdout: None,
        })),
        source: Box::new(ScalewayBackendError::Validation(String::from(
            "cannot delete",
        ))),
        warnings: Vec::new(),
    }
}

#[rstest]
#[case::status_7(Some(7), "remote command exited with status 7")]
#[case::status_0(Some(0), "remote command exited with status 0")]
#[case::missing(None, "remote command terminated without an exit status")]
fn teardown_failure_reports_the_preserved_remote_status(
    #[case] exit_code: Option<i32>,
    #[case] expected: &str,
) {
    let error = teardown_failure_with_status(exit_code);
    assert_eq!(
        error.exit_code(),
        exit_code,
        "the accessor must preserve the remote status through teardown"
    );

    let rendered = CliError::Run {
        error: Box::new(error),
    }
    .to_string();
    assert!(
        rendered.contains("failed to destroy instance"),
        "the teardown failure must still be named: {rendered}"
    );
    assert!(
        rendered.contains(expected),
        "the preserved status must be reported: {rendered}"
    );
}
