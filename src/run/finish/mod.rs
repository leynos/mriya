//! Cleanup and outcome composition for the run orchestrator.
//!
//! Every exit passes through one place: the provisioned scope runs the same
//! interruptible ownership-aware cleanup once, and these functions compose the
//! structured result the CLI prints from the outcome it recorded. Keeping
//! composition separate from the cleanup call lets the scope own the single
//! teardown invocation while the primary failure and the cleanup residue are
//! still reported together.

use std::fmt::Display;

use super::{
    CleanupOutcome,
    ObservedRun,
    RunOrchestrator,
    error::{RunCancellation, RunCleanupFailure, RunError, render_unknown_outcome_recovery},
};
use crate::{
    backend::Backend,
    bench::{observe::Observation, record::PhaseKind},
    cancel::{Cancellation, Signal},
    cleanup::CleanupReport,
    ownership::{ClearOutcome, JournalRef, RecoveryHint, ResourceLedger},
    sync::CommandRunner,
};

impl<B, R> RunOrchestrator<B, R>
where
    B: Backend,
    B::Error: Display + Send + Sync + std::error::Error + 'static,
    R: CommandRunner,
{
    /// Runs backend cleanup, aborting it when a second signal arrives.
    ///
    /// Cleanup is reported as the teardown phase on every exit, so a benchmark
    /// sees what teardown cost rather than only that it happened. The
    /// provisioned scope calls this from its teardown closure, so every
    /// resolved outcome runs it exactly once.
    pub(super) async fn cleanup(
        &self,
        ledger: &ResourceLedger,
        cancellation: &Cancellation,
    ) -> CleanupOutcome {
        self.observer
            .observe(Observation::PhaseStarted(PhaseKind::Teardown));
        let started = std::time::Instant::now();
        let outcome = tokio::select! {
            result = self.backend.cleanup(ledger) => match result {
                Ok(report) => CleanupOutcome::Completed(report),
                Err(error) => CleanupOutcome::Failed(error),
            },
            () = cancellation.repeated() => CleanupOutcome::Interrupted,
        };
        self.observer.observe(Observation::PhaseFinished {
            phase: PhaseKind::Teardown,
            duration: started.elapsed(),
            succeeded: matches!(outcome, CleanupOutcome::Completed(_)),
        });
        outcome
    }
}

/// Composes a successful run from the outcome its teardown recorded.
///
/// A cleanup that verified every postcondition returns the observed run and
/// the notes gathered before teardown. A cleanup that could not verify its
/// postconditions is a teardown failure carrying the completed run, so the
/// workload's measurements and remote status are not discarded. An interrupted
/// cleanup keeps the completed output in the structured cleanup failure.
pub(super) fn finish_success<BackendError>(
    ledger: &ResourceLedger,
    completion: RunCompletion,
    cancellation: &Cancellation,
    outcome: CleanupOutcome,
) -> Result<(ObservedRun, Vec<String>), RunError<BackendError>>
where
    BackendError: std::error::Error + 'static,
{
    let RunCompletion {
        observed,
        mut warnings,
    } = completion;
    match outcome {
        CleanupOutcome::Completed(report) => {
            collect_report_notes(&report, &mut warnings);
            let kept = clear_journal(ledger, &mut warnings);
            // A signal that arrived while cleanup ran still makes this an
            // interrupted run, even though every postcondition verified.
            if let Some(signal) = cancellation.signal() {
                return Err(RunError::Cancelled(Box::new(RunCancellation {
                    signal,
                    cleanup: None,
                    recovery: kept,
                    warnings,
                })));
            }
            Ok((observed, warnings))
        }
        CleanupOutcome::Failed(error) => Err(RunError::Teardown {
            completed: Some(Box::new(observed)),
            source: Box::new(error),
            warnings,
        }),
        CleanupOutcome::Interrupted => Err(RunError::Cleanup {
            failure: Box::new(RunCleanupFailure {
                primary: None,
                output: Some(observed.output),
                cleanup: None,
                cleanup_verified: false,
                recovery: ledger.journal_path().map(RecoveryHint::journal_kept),
                interrupted: true,
                signal: cancellation.signal(),
                warnings,
            }),
        }),
    }
}

/// Composes a failed run from the outcome its teardown recorded.
///
/// A cleanup that verified every postcondition settles the journal and leaves
/// the primary failure as the report, unless preserved resources, a signal
/// during cleanup, or a kept journal still need the operator's attention.
pub(super) fn finish_failure<BackendError>(
    ledger: &ResourceLedger,
    failure: RunFailureInputs<BackendError>,
    cancellation: &Cancellation,
    outcome: CleanupOutcome,
) -> RunError<BackendError>
where
    BackendError: std::error::Error + 'static,
{
    let RunFailureInputs {
        primary,
        mut warnings,
    } = failure;
    match outcome {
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
                    recovery: kept,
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
                recovery: ledger.journal_path().map(RecoveryHint::journal_kept),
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
                recovery: ledger.journal_path().map(RecoveryHint::journal_kept),
                interrupted: true,
                signal: cancellation.signal(),
                warnings,
            }),
        },
    }
}

/// The failure that raced a signal and the notes gathered before teardown.
///
/// A cancellation has no field for a racing step failure when cleanup
/// verified, so it is kept as a warning; when cleanup failed it becomes the
/// cleanup failure's primary, so the failure stays visible beside the residue.
pub(super) struct CancelledContext<BackendError>
where
    BackendError: std::error::Error + 'static,
{
    /// A step failure observed while the signal was handled, if any.
    pub(super) primary: Option<RunError<BackendError>>,
    /// Notes gathered before cleanup, such as a failed cache release.
    pub(super) warnings: Vec<String>,
}

/// Composes a cancelled run from the outcome its teardown recorded.
pub(super) fn finish_cancelled<BackendError>(
    ledger: &ResourceLedger,
    context: CancelledContext<BackendError>,
    cancellation: &Cancellation,
    outcome: CleanupOutcome,
) -> RunError<BackendError>
where
    BackendError: std::error::Error + 'static,
{
    let CancelledContext {
        primary,
        mut warnings,
    } = context;
    let signal = cancellation.signal().unwrap_or(Signal::Interrupt);
    match outcome {
        CleanupOutcome::Completed(report) => {
            collect_report_notes(&report, &mut warnings);
            let kept = clear_journal(ledger, &mut warnings);
            if let Some(step_error) = primary {
                warnings.push(format!(
                    "a step failed while the signal was handled: {step_error}"
                ));
            }
            RunError::Cancelled(Box::new(RunCancellation {
                signal,
                cleanup: None,
                recovery: kept,
                warnings,
            }))
        }
        CleanupOutcome::Failed(error) => RunError::Cancelled(Box::new(RunCancellation {
            signal,
            cleanup: Some(Box::new(RunCleanupFailure {
                primary: primary.map(Box::new),
                output: None,
                cleanup: Some(error),
                cleanup_verified: false,
                recovery: ledger.journal_path().map(RecoveryHint::journal_kept),
                interrupted: false,
                signal: Some(signal),
                warnings,
            })),
            recovery: ledger.journal_path().map(RecoveryHint::journal_kept),
            warnings: Vec::new(),
        })),
        CleanupOutcome::Interrupted => RunError::Cancelled(Box::new(RunCancellation {
            signal,
            cleanup: Some(Box::new(RunCleanupFailure {
                primary: primary.map(Box::new),
                output: None,
                cleanup: None,
                cleanup_verified: false,
                recovery: ledger.journal_path().map(RecoveryHint::journal_kept),
                interrupted: true,
                signal: Some(signal),
                warnings,
            })),
            recovery: ledger.journal_path().map(RecoveryHint::journal_kept),
            warnings: Vec::new(),
        })),
    }
}

/// Removes the journal after verified cleanup, noting a failure.
///
/// Returns the typed hint when a journal remains on disk: either the outcome is
/// unknown (so recovery must reconcile the tag first) or the removal failed.
/// An in-memory ledger has no journal to keep, so its unknown-outcome note
/// names the allocation tag instead of promising a replay that cannot happen.
fn clear_journal(ledger: &ResourceLedger, warnings: &mut Vec<String>) -> Option<RecoveryHint> {
    let journal = ledger.journal_path();
    if ledger.has_unknown_outcome() {
        warnings.push(unknown_outcome_note(ledger, journal.as_ref()));
        return journal.map(RecoveryHint::journal_kept);
    }
    match ledger.clear_journal() {
        Ok(ClearOutcome::Cleared) => None,
        // The flag was checked above, but another thread may have set it; the
        // journal is the safe state either way.
        Ok(ClearOutcome::KeptUnknownOutcome) => {
            warnings.push(unknown_outcome_note(ledger, journal.as_ref()));
            journal.map(RecoveryHint::journal_kept)
        }
        Err(error) => {
            warnings.push(format!(
                "could not remove the recovery journal: {message}",
                message = error.message
            ));
            journal.map(RecoveryHint::journal_kept)
        }
    }
}

/// Describes an unknown allocation outcome, naming the tag and whether a
/// journal survives for recovery.
///
/// Only a journal-backed allocation may be replayed. Telling the operator to
/// run `mriya recover` for an in-memory ledger would send them to a command
/// that cannot find the allocation; the tag is what they can still correlate
/// with the provider's own metadata. The recovery clause itself is produced by
/// the typed renderer, so this note carries the data and not the instructions.
fn unknown_outcome_note(ledger: &ResourceLedger, journal: Option<&JournalRef>) -> String {
    let tag = ledger.tag();
    journal.map_or_else(
        || {
            format!(
                "an allocation outcome is unknown; no recovery journal exists for allocation {tag}"
            )
        },
        |reference| {
            format!(
                "an allocation outcome is unknown; kept the recovery journal at {reference}; \
                 {recovery}",
                recovery = render_unknown_outcome_recovery(),
            )
        },
    )
}

/// A completed run and the notes gathered before cleanup.
#[derive(Debug)]
pub struct RunCompletion {
    /// The run that completed, including its optional probe outputs.
    pub observed: ObservedRun,
    /// Notes gathered before cleanup ran, such as a failed cache release.
    pub warnings: Vec<String>,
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

/// Adds cleanup warnings and preserved resource identifiers to `warnings`.
pub(super) fn collect_report_notes(report: &CleanupReport, warnings: &mut Vec<String>) {
    warnings.extend(report.warnings.iter().cloned());
    for resource in &report.preserved {
        warnings.push(format!("preserved {resource} and left it detached"));
    }
}

#[cfg(test)]
mod tests;
