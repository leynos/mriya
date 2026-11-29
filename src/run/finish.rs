//! Cleanup and outcome composition for the run orchestrator.
//!
//! Every exit passes through one place: the successful path, the failure path,
//! and the cancellation path all call the same interruptible cleanup, then
//! compose the structured result the CLI prints.

use std::fmt::Display;

use camino::Utf8PathBuf;

use super::{
    CleanupOutcome,
    RunOrchestrator,
    error::{RunCancellation, RunCleanupFailure, RunError, RunOutcome},
};
use crate::{
    backend::Backend,
    cancel::{Cancellation, Signal},
    cleanup::CleanupReport,
    ownership::ResourceLedger,
    sync::{CommandRunner, RemoteCommandOutput},
};

impl<B, R> RunOrchestrator<B, R>
where
    B: Backend,
    B::Error: Display + Send + Sync + std::error::Error + 'static,
    R: CommandRunner,
{
    /// Returns cached provisioning output on success, or the cleanup failure.
    pub(super) async fn finish_success(
        &self,
        ledger: &ResourceLedger,
        completion: RunCompletion,
        cancellation: &Cancellation,
    ) -> Result<RunOutcome, RunError<B::Error>> {
        let RunCompletion {
            output,
            mut warnings,
        } = completion;
        match self.cleanup(ledger, cancellation).await {
            CleanupOutcome::Completed(report) => {
                collect_report_notes(&report, &mut warnings);
                let kept = clear_journal(ledger, &mut warnings);
                // A signal that arrived while cleanup ran still makes this an
                // interrupted run, even though every postcondition verified.
                if let Some(signal) = cancellation.signal() {
                    return Err(RunError::Cancelled(Box::new(RunCancellation {
                        signal,
                        cleanup: None,
                        journal: kept,
                        warnings,
                    })));
                }
                Ok(RunOutcome { output, warnings })
            }
            CleanupOutcome::Failed(error) => Err(RunError::Cleanup {
                failure: Box::new(RunCleanupFailure {
                    primary: None,
                    output: Some(output),
                    cleanup: Some(error),
                    cleanup_verified: false,
                    journal: ledger.journal_path(),
                    interrupted: false,
                    signal: cancellation.signal(),
                    warnings,
                }),
            }),
            CleanupOutcome::Interrupted => Err(RunError::Cleanup {
                failure: Box::new(RunCleanupFailure {
                    primary: None,
                    output: Some(output),
                    cleanup: None,
                    cleanup_verified: false,
                    journal: ledger.journal_path(),
                    interrupted: true,
                    signal: cancellation.signal(),
                    warnings,
                }),
            }),
        }
    }

    /// Cleans up after a failed step and returns the error to report.
    pub(super) async fn finish_failure(
        &self,
        ledger: &ResourceLedger,
        failure: RunFailureInputs<B::Error>,
        cancellation: &Cancellation,
    ) -> RunError<B::Error> {
        let RunFailureInputs {
            primary,
            mut warnings,
        } = failure;
        match self.cleanup(ledger, cancellation).await {
            CleanupOutcome::Completed(report) => {
                // Cleanup verified every postcondition, so the journal has
                // nothing left to recover; leaving it would make every later
                // `mriya recover` replay a settled allocation.
                collect_report_notes(&report, &mut warnings);
                let kept = clear_journal(ledger, &mut warnings);
                // The primary failure is still the reason the run failed, but
                // preserved volumes, a kept journal, or a signal during cleanup
                // must reach the operator rather than be dropped with it.
                let signal = cancellation.signal();
                let no_signal_or_journal = signal.is_none() && kept.is_none();
                let nothing_to_report = no_signal_or_journal && warnings.is_empty();
                if nothing_to_report {
                    return primary;
                }
                RunError::Cleanup {
                    failure: Box::new(RunCleanupFailure {
                        primary: Some(Box::new(primary)),
                        output: None,
                        cleanup: None,
                        cleanup_verified: true,
                        journal: kept,
                        interrupted: false,
                        signal,
                        warnings,
                    }),
                }
            }
            CleanupOutcome::Failed(error) => RunError::Cleanup {
                failure: Box::new(RunCleanupFailure {
                    primary: Some(Box::new(primary)),
                    output: None,
                    cleanup: Some(error),
                    cleanup_verified: false,
                    journal: ledger.journal_path(),
                    interrupted: false,
                    signal: cancellation.signal(),
                    warnings,
                }),
            },
            CleanupOutcome::Interrupted => RunError::Cleanup {
                failure: Box::new(RunCleanupFailure {
                    primary: Some(Box::new(primary)),
                    output: None,
                    cleanup: None,
                    cleanup_verified: false,
                    journal: ledger.journal_path(),
                    interrupted: true,
                    signal: cancellation.signal(),
                    warnings,
                }),
            },
        }
    }

    /// Cleans up after a cancellation and returns the cancellation to report.
    pub(super) async fn finish_cancelled(
        &self,
        ledger: &ResourceLedger,
        mut warnings: Vec<String>,
        cancellation: &Cancellation,
    ) -> RunError<B::Error> {
        let signal = cancellation.signal().unwrap_or(Signal::Interrupt);
        match self.cleanup(ledger, cancellation).await {
            CleanupOutcome::Completed(report) => {
                collect_report_notes(&report, &mut warnings);
                let kept = clear_journal(ledger, &mut warnings);
                RunError::Cancelled(Box::new(RunCancellation {
                    signal,
                    cleanup: None,
                    journal: kept,
                    warnings,
                }))
            }
            CleanupOutcome::Failed(error) => RunError::Cancelled(Box::new(RunCancellation {
                signal,
                cleanup: Some(Box::new(RunCleanupFailure {
                    primary: None,
                    output: None,
                    cleanup: Some(error),
                    cleanup_verified: false,
                    journal: ledger.journal_path(),
                    interrupted: false,
                    signal: Some(signal),
                    warnings,
                })),
                journal: ledger.journal_path(),
                warnings: Vec::new(),
            })),
            CleanupOutcome::Interrupted => RunError::Cancelled(Box::new(RunCancellation {
                signal,
                cleanup: Some(Box::new(RunCleanupFailure {
                    primary: None,
                    output: None,
                    cleanup: None,
                    cleanup_verified: false,
                    journal: ledger.journal_path(),
                    interrupted: true,
                    signal: Some(signal),
                    warnings,
                })),
                journal: ledger.journal_path(),
                warnings: Vec::new(),
            })),
        }
    }

    /// Runs backend cleanup, aborting it when a second signal arrives.
    pub(super) async fn cleanup(
        &self,
        ledger: &ResourceLedger,
        cancellation: &Cancellation,
    ) -> CleanupOutcome {
        tokio::select! {
            result = self.backend.cleanup(ledger) => match result {
                Ok(report) => CleanupOutcome::Completed(report),
                Err(error) => CleanupOutcome::Failed(error),
            },
            () = cancellation.repeated() => CleanupOutcome::Interrupted,
        }
    }
}

/// Removes the journal after verified cleanup, noting a failure.
///
/// Returns the journal path when it remains on disk: either the outcome is
/// unknown (so recovery must reconcile the tag first) or the removal failed.
fn clear_journal(ledger: &ResourceLedger, warnings: &mut Vec<String>) -> Option<Utf8PathBuf> {
    if ledger.has_unknown_outcome() {
        let note = ledger
            .journal_path()
            .map_or_else(String::new, |path| format!(" at {path}"));
        warnings.push(format!(
            "an allocation outcome is unknown; kept the recovery journal{note}; \
             run `mriya recover` to reconcile it"
        ));
        return ledger.journal_path();
    }
    if let Err(error) = ledger.clear_journal() {
        warnings.push(format!(
            "could not remove the recovery journal: {message}",
            message = error.message
        ));
        return ledger.journal_path();
    }
    None
}

/// A failed step and the notes gathered before cleanup.
#[derive(Debug)]
pub struct RunFailureInputs<BackendError>
where
    BackendError: std::error::Error + 'static,
{
    /// The failure that triggered cleanup.
    pub primary: RunError<BackendError>,
    /// Notes gathered before cleanup ran, such as a failed cache release.
    pub warnings: Vec<String>,
}

/// A completed remote command and the notes gathered before cleanup.
#[derive(Debug)]
pub struct RunCompletion {
    /// Output of the remote command.
    pub output: RemoteCommandOutput,
    /// Notes gathered before cleanup ran, such as a failed cache release.
    pub warnings: Vec<String>,
}

/// Adds cleanup warnings and preserved resource identifiers to `warnings`.
pub(super) fn collect_report_notes(report: &CleanupReport, warnings: &mut Vec<String>) {
    warnings.extend(report.warnings.iter().cloned());
    for resource in &report.preserved {
        warnings.push(format!("preserved {resource} and left it detached"));
    }
}

#[cfg(test)]
mod tests {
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
}
