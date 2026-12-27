//! Unit tests for the format marker's lifetime in the init work closure.
//!
//! The marker is what makes recovery preserve a volume that may hold a
//! filesystem. These tests fix the boundary: a command that never started
//! clears it, every other format failure keeps it.

use std::sync::Mutex;

use rstest::rstest;

use super::*;
use crate::{
    backend::InstanceHandle,
    cancel::Cancellation,
    init::{
        retain::tests::{
            CleanupMode,
            FakeBackend,
            FakeError,
            FakeWriter,
            ledger_with_owned_volume,
            request,
            sync_config,
            volume,
        },
        teardown::{TeardownOutcome, TeardownScope},
    },
    ownership::ResourceLedger,
    provisioned::TeardownCause,
    sync::{SyncError, Syncer},
    test_support::ScriptedRunner,
};

/// One scripted format outcome and whether it proves mkfs never started.
#[derive(Clone, Copy, Debug)]
enum FormatFailure {
    /// The SSH command could not be spawned.
    Spawn,
    /// The SSH connection failed after the remote command may have started.
    Transport,
    /// Output forwarding failed after the remote command started.
    Forwarding,
    /// Waiting for the started command failed.
    Wait,
    /// The remote command started and exited non-zero.
    NonZeroExit,
}

impl FormatFailure {
    /// Arms `runner` with this failure after a successful readiness probe.
    fn script(self, runner: &ScriptedRunner) {
        match self {
            Self::Spawn => runner.push_error(SyncError::Spawn {
                program: String::from("ssh"),
                message: String::from("no such file"),
            }),
            Self::Forwarding => runner.push_error(SyncError::Forwarding {
                program: String::from("ssh"),
                message: String::from("output pipe closed"),
            }),
            Self::Wait => runner.push_error(SyncError::Wait {
                program: String::from("ssh"),
                message: String::from("wait failed"),
                stop_note: String::new(),
            }),
            Self::Transport => runner.push_error(SyncError::CommandFailure {
                program: String::from("ssh"),
                status: Some(255),
                status_text: String::from("255"),
                stderr: String::from("connection reset"),
            }),
            Self::NonZeroExit => {
                runner.push_output(Some(1), String::new(), String::from("mkfs failed"));
            }
        }
    }
}

/// Runs the work closure and the failure teardown with the scripted format
/// failure, returning the volumes the teardown preserved.
async fn run_failure(case: FormatFailure) -> (ResourceLedger, StepFailure<FakeError>, Vec<String>) {
    let backend = FakeBackend::new(CleanupMode::Completed).with_ready_helper();
    let runner = ScriptedRunner::new();
    // The authenticated readiness probe succeeds; the format call follows.
    runner.push_output(Some(0), String::new(), String::new());
    case.script(&runner);
    let syncer = Syncer::new(sync_config(), runner).expect("the syncer must build");
    let orchestrator = InitOrchestrator::new(backend.clone(), syncer, FakeWriter::new(false));

    let request = request();
    let ledger = ledger_with_owned_volume(None);
    let handle = InstanceHandle {
        id: String::from("srv-1"),
        zone: String::from("fr-par-1"),
        boot_volume: None,
        provisioned: None,
    };
    let volume = volume();
    let cancellation = Cancellation::never();
    let error = orchestrator
        .run_work(InitWork {
            handle: &handle,
            volume: &volume,
            ledger: &ledger,
            cancellation: &cancellation,
        })
        .await
        .expect_err("the scripted format failure must surface");

    // The provisioned scope's failure teardown is what decides the volume's
    // fate from the marker the work closure left behind.
    let context = InitContext {
        request: &request,
        ledger: &ledger,
        cancellation: &cancellation,
    };
    let outcome = Mutex::new(TeardownOutcome::default());
    orchestrator
        .tear_down(
            TeardownScope {
                context: &context,
                volume: &volume,
            },
            TeardownCause::WorkFailed,
            &outcome,
        )
        .await
        .expect("the failure teardown records its cleanup outcome");
    (ledger, error, backend.preserved_ids())
}

/// A failure after the remote command may have started keeps the marker, so
/// teardown preserves a volume that could already hold a filesystem.
#[rstest]
#[case::transport(FormatFailure::Transport, true)]
#[case::forwarding(FormatFailure::Forwarding, true)]
#[case::wait(FormatFailure::Wait, true)]
#[case::non_zero_exit(FormatFailure::NonZeroExit, true)]
#[case::spawn(FormatFailure::Spawn, false)]
#[tokio::test]
async fn a_format_failure_keeps_the_marker_unless_mkfs_cannot_have_started(
    #[case] case: FormatFailure,
    #[case] expected_marker: bool,
) {
    let (ledger, error, preserved) = run_failure(case).await;

    assert!(
        matches!(error, StepFailure::Error(InitError::Format { .. })),
        "the format failure must stay a typed format error"
    );
    assert_eq!(
        ledger.has_format_pending(),
        expected_marker,
        "{case:?} must {} the format marker",
        if expected_marker { "keep" } else { "clear" }
    );
    assert_eq!(
        ledger.format_pending_volume(),
        expected_marker.then_some(String::from("vol-1")),
        "{case:?} must {} the marked volume",
        if expected_marker { "keep" } else { "clear" }
    );
    assert_eq!(
        preserved.contains(&String::from("vol-1")),
        expected_marker,
        "{case:?} must {} the volume during teardown, preserved={preserved:?}",
        if expected_marker {
            "preserve"
        } else {
            "delete"
        }
    );
}

/// A successful format leaves the marker for the success teardown, which
/// clears it after recording the retained disposition.
#[tokio::test]
async fn a_successful_format_leaves_the_marker_for_the_success_teardown() {
    let backend = FakeBackend::new(CleanupMode::Completed).with_ready_helper();
    let runner = ScriptedRunner::new();
    runner.push_output(Some(0), String::new(), String::new());
    runner.push_output(Some(0), String::new(), String::new());
    let syncer = Syncer::new(sync_config(), runner).expect("the syncer must build");
    let orchestrator = InitOrchestrator::new(backend, syncer, FakeWriter::new(false));

    let ledger = ledger_with_owned_volume(None);
    let handle = InstanceHandle {
        id: String::from("srv-1"),
        zone: String::from("fr-par-1"),
        boot_volume: None,
        provisioned: None,
    };
    let volume = volume();
    let cancellation = Cancellation::never();

    let outcome = orchestrator
        .run_work(InitWork {
            handle: &handle,
            volume: &volume,
            ledger: &ledger,
            cancellation: &cancellation,
        })
        .await;

    assert!(outcome.is_ok(), "the scripted format must succeed");
    assert!(
        ledger.has_format_pending(),
        "the success teardown clears the marker after promoting the volume"
    );
    assert_eq!(
        ledger.format_pending_volume(),
        Some(String::from("vol-1")),
        "the marker must name the cache volume that was formatted"
    );
}
