//! Unit tests for outcome composition around cleanup.

use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};

use super::*;
use crate::{
    backend::BackendFuture,
    cancel::CancelHandle,
    cleanup::CleanupFailure,
    ownership::ResourceRef,
    sync::{SyncConfig, Syncer},
    test_support::ScriptedRunner,
};

/// Provider failure raised by the fake backend.
#[derive(Debug, thiserror::Error)]
#[error("fake backend failure")]
struct FakeError;

/// Cleanup outcome the fake reports.
#[derive(Clone, Copy, Debug)]
enum Mode {
    /// Cleanup verifies every postcondition.
    Completed,
    /// Cleanup reports residue.
    Failed,
}

/// Backend that reports a scripted cleanup outcome.
#[derive(Clone, Debug)]
struct FakeBackend {
    /// Scripted outcome.
    mode: Mode,
    /// Cleanup calls observed.
    calls: Arc<AtomicUsize>,
}

/// The residue the fake reports when cleanup fails.
fn cleanup_failure() -> CleanupFailure {
    let mut failure = CleanupFailure::new();
    failure.add(ResourceRef::server("srv-1", "zone"), "denied");
    failure
}

impl Backend for FakeBackend {
    type Error = FakeError;

    fn preflight<'a>(
        &'a self,
        _request: &'a crate::backend::InstanceRequest,
    ) -> BackendFuture<'a, crate::boot_volume::BootVolumePlan, Self::Error> {
        Box::pin(async { Err(FakeError) })
    }

    fn create<'a>(
        &'a self,
        _request: &'a crate::backend::InstanceRequest,
        _ledger: &'a ResourceLedger,
    ) -> BackendFuture<'a, crate::backend::InstanceHandle, Self::Error> {
        Box::pin(async { Err(FakeError) })
    }

    fn wait_for_ready<'a>(
        &'a self,
        _handle: &'a crate::backend::InstanceHandle,
    ) -> BackendFuture<'a, crate::backend::InstanceNetworking, Self::Error> {
        Box::pin(async { Err(FakeError) })
    }

    fn destroy(
        &self,
        _handle: crate::backend::InstanceHandle,
    ) -> BackendFuture<'_, (), Self::Error> {
        Box::pin(async { Err(FakeError) })
    }

    fn cleanup<'a>(
        &'a self,
        _ledger: &'a ResourceLedger,
    ) -> BackendFuture<'a, CleanupReport, CleanupFailure> {
        self.calls.fetch_add(1, Ordering::Relaxed);
        let mode = self.mode;
        Box::pin(async move {
            match mode {
                Mode::Completed => Ok(CleanupReport::default()),
                Mode::Failed => Err(cleanup_failure()),
            }
        })
    }
}

impl crate::volume::VolumeBackend for FakeBackend {
    fn create_volume<'a>(
        &'a self,
        _request: &'a crate::volume::VolumeRequest,
        _ledger: &'a ResourceLedger,
    ) -> BackendFuture<'a, crate::volume::VolumeHandle, Self::Error> {
        Box::pin(async { Err(FakeError) })
    }
}

fn orchestrator(backend: FakeBackend) -> RunOrchestrator<FakeBackend, ScriptedRunner> {
    let syncer = Syncer::new(
        SyncConfig {
            rsync_bin: String::from("rsync"),
            ssh_bin: String::from("ssh"),
            ssh_user: String::from("ubuntu"),
            remote_path: String::from("/remote"),
            ssh_batch_mode: true,
            ssh_strict_host_key_checking: false,
            ssh_known_hosts_file: String::from("/dev/null"),
            ssh_identity_file: None,
            volume_mount_path: String::from("/mriya"),
            route_build_caches: true,
            create_cache_directories: true,
        },
        ScriptedRunner::default(),
    )
    .expect("the syncer must build");
    RunOrchestrator::new(backend, syncer)
}

fn ledger() -> ResourceLedger {
    ResourceLedger::in_memory(crate::ownership::AllocationScope::new("zone", "project"))
}

#[tokio::test]
async fn a_failure_with_verified_cleanup_keeps_the_primary_error() {
    let backend = FakeBackend {
        mode: Mode::Completed,
        calls: Arc::new(AtomicUsize::new(0)),
    };
    let orchestrator = orchestrator(backend.clone());
    let ledger = ledger();
    let cancellation = Cancellation::never();

    let error = orchestrator
        .finish_failure(
            &ledger,
            RunFailureInputs {
                primary: RunError::Provision(FakeError),
                warnings: Vec::new(),
            },
            &cancellation,
        )
        .await;

    assert!(matches!(error, RunError::Provision(FakeError)), "{error:?}");
    assert_eq!(backend.calls.load(Ordering::Relaxed), 1);
}

#[tokio::test]
async fn a_failure_with_residue_reports_the_cleanup_failure() {
    let backend = FakeBackend {
        mode: Mode::Failed,
        calls: Arc::new(AtomicUsize::new(0)),
    };
    let orchestrator = orchestrator(backend);
    let ledger = ledger();
    let cancellation = Cancellation::never();

    let error = orchestrator
        .finish_failure(
            &ledger,
            RunFailureInputs {
                primary: RunError::Provision(FakeError),
                warnings: vec![String::from("cache release failed")],
            },
            &cancellation,
        )
        .await;

    let RunError::Cleanup { failure } = error else {
        panic!("expected a cleanup failure, got {error:?}");
    };
    let rendered = failure.to_string();
    assert!(rendered.contains("srv-1"), "{rendered}");
    assert!(rendered.contains("cache release failed"), "{rendered}");
    assert!(
        rendered.contains("after: failed to create instance"),
        "{rendered}"
    );
}

#[tokio::test]
async fn a_cancelled_run_with_verified_cleanup_reports_the_signal() {
    let backend = FakeBackend {
        mode: Mode::Completed,
        calls: Arc::new(AtomicUsize::new(0)),
    };
    let orchestrator = orchestrator(backend);
    let ledger = ledger();
    let (handle, cancellation) = CancelHandle::channel();
    handle.cancel(Signal::Interrupt);

    let error = orchestrator
        .finish_cancelled(&ledger, Vec::new(), &cancellation)
        .await;

    let RunError::Cancelled(cancelled) = error else {
        panic!("expected a cancellation, got {error:?}");
    };
    assert_eq!(cancelled.signal.exit_code(), 130);
    assert!(cancelled.cleanup.is_none());
}

/// A successful remote command output for composition tests.
fn success_output() -> RemoteCommandOutput {
    RemoteCommandOutput {
        exit_code: Some(0),
        stdout: String::new(),
        stderr: String::new(),
    }
}

/// Sink whose journal writes succeed but whose removal fails.
#[derive(Debug)]
struct UnclearableSink;

impl crate::ownership::LedgerSink for UnclearableSink {
    fn persist(
        &self,
        _snapshot: &crate::ownership::LedgerSnapshot,
    ) -> Result<(), crate::ownership::LedgerPersistError> {
        Ok(())
    }

    fn location(&self) -> Option<camino::Utf8PathBuf> {
        Some(camino::Utf8PathBuf::from("/tmp/journal.json"))
    }

    fn clear(&self) -> Result<(), crate::ownership::LedgerPersistError> {
        Err(crate::ownership::LedgerPersistError::new("read-only"))
    }
}

#[tokio::test]
async fn a_journal_that_cannot_be_removed_is_reported_as_a_warning() {
    let backend = FakeBackend {
        mode: Mode::Completed,
        calls: Arc::new(AtomicUsize::new(0)),
    };
    let orchestrator = orchestrator(backend);
    let ledger = ResourceLedger::with_sink(
        crate::ownership::AllocationScope::new("zone", "project"),
        Arc::new(UnclearableSink),
    );
    let cancellation = Cancellation::never();

    let outcome = orchestrator
        .finish_success(
            &ledger,
            RunCompletion {
                output: success_output(),
                warnings: Vec::new(),
            },
            &cancellation,
        )
        .await
        .expect("verified cleanup succeeds");

    assert!(
        outcome
            .warnings
            .iter()
            .any(|warning| warning.contains("could not remove the recovery journal")),
        "{:?}",
        outcome.warnings
    );
}

#[tokio::test]
async fn an_unknown_outcome_keeps_the_journal_and_warns() {
    let backend = FakeBackend {
        mode: Mode::Completed,
        calls: Arc::new(AtomicUsize::new(0)),
    };
    let orchestrator = orchestrator(backend);
    let ledger = ledger();
    ledger.mark_outcome_unknown();
    let cancellation = Cancellation::never();

    let outcome = orchestrator
        .finish_success(
            &ledger,
            RunCompletion {
                output: success_output(),
                warnings: Vec::new(),
            },
            &cancellation,
        )
        .await
        .expect("verified cleanup succeeds");

    assert!(
        outcome
            .warnings
            .iter()
            .any(|warning| warning.contains("kept the recovery journal")),
        "{:?}",
        outcome.warnings
    );
}
