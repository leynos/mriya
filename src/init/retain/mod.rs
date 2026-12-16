//! Retaining the formatted volume and recording its identifier.
//!
//! Once formatting succeeds the volume belongs to the user: it is promoted to
//! `Retained` before cleanup runs, so cleanup detaches but never deletes it,
//! and its identifier is written to configuration.
//!
//! A promotion that cannot be persisted still runs helper cleanup. The journal
//! is then removed only when the formatted volume is safe from a later replay
//! *and* the helpers were verified gone: either the retry recorded the volume as
//! retained, or the journal was removed after a verified cleanup. When helper
//! cleanup stopped as `Failed` or `Interrupted`, the journal is both the record
//! that protects the formatted volume and the only durable record of the
//! unresolved helpers, so it is kept — deleting it would make the helpers
//! unrecoverable. Recovery preserves a volume whose format marker names it, so a
//! kept journal is still safe for the cache.

use std::fmt::Display;

use super::{
    CleanupOutcome,
    InitError,
    InitOrchestrator,
    InitOutcome,
    InitRecovery,
    failure::after_volume,
    finish::InitContext,
    outcome::{render_init_recovery, retained_note},
};
use crate::{
    backend::Backend,
    cancel::Signal,
    cleanup::CleanupFailure,
    config_store::ConfigWriter,
    ownership::{
        ClearOutcome,
        Disposition,
        LedgerError,
        ResourceKind,
        ResourceLedger,
        ResourceRef,
    },
    sync::CommandRunner,
    volume::{VolumeBackend, VolumeHandle},
};

/// Why helper cleanup did not complete, before the volume context is added.
///
/// Keeping the cause unwrapped lets the caller attach the retained-volume note
/// exactly once and keeps the typed failure available for the error chain.
pub(super) enum CleanupStop {
    /// Cleanup ran but could not verify its postconditions.
    Failed(CleanupFailure),
    /// A second signal stopped cleanup.
    Interrupted,
}

/// Composes the retained-volume note for a cleanup that did not complete.
///
/// The journal still says `Owned` unless the retention retry below succeeds.
/// The retry is attempted, but the journal is never removed on this path:
/// helper cleanup stopped as `Failed` or `Interrupted`, so at least one helper
/// is unresolved and the journal is its only durable record.
///
/// The journal is not a risk to the formatted volume. Recovery preserves a
/// volume named by the format marker before it runs cleanup, so a replay
/// detaches the cache rather than deleting it. Keeping the journal therefore
/// meets both requirements: the formatted volume stays protected, and the
/// unresolved helpers stay recoverable by `mriya recover` after the command
/// exits.
fn incomplete_cleanup_note(
    context: &InitContext<'_>,
    volume: &VolumeHandle,
    stop: CleanupStop,
) -> (String, Option<CleanupFailure>) {
    let persisted = context
        .ledger
        .promote(
            ResourceKind::InstanceVolume,
            &volume.id,
            Disposition::Retained,
        )
        .is_ok();
    // Helper cleanup is unresolved on this path, so the journal is never
    // removed: it is the only durable record of the helpers that still need
    // replaying. Removing it to protect the formatted volume would trade one
    // leak for another; keeping it protects both, because recovery preserves a
    // volume the format marker names.
    let journal_state = if persisted {
        // The volume is now durably retained, so a replay cannot delete it. The
        // journal still stays, because it names the unresolved helpers.
        String::from("the journal now records the volume as retained")
    } else {
        render_init_recovery(&InitRecovery::JournalStillRecordsOwned {
            journal: context.ledger.journal_path(),
        })
    };
    let helper_note = render_init_recovery(&InitRecovery::JournalKeptForUnresolvedHelpers {
        journal: context.ledger.journal_path(),
    });
    let (cleanup_note, cleanup_failure) = match stop {
        CleanupStop::Failed(failure) => (format!("cleanup also failed: {failure}"), Some(failure)),
        CleanupStop::Interrupted => (
            render_init_recovery(&InitRecovery::CleanupInterrupted {
                retained_volume: None,
                journal: None,
            }),
            None,
        ),
    };
    (
        format!(
            "{retained}; {cleanup_note}; {journal_state}; {helper_note}",
            retained = retained_note(&volume.id)
        ),
        cleanup_failure,
    )
}

impl<B, R, W> InitOrchestrator<B, R, W>
where
    B: Backend + VolumeBackend,
    B::Error: Display + Send + Sync + std::error::Error + 'static,
    R: CommandRunner,
    W: ConfigWriter,
{
    /// Marks the created volume as retained, refusing to continue unless the
    /// ledger and journal agree.
    pub(super) fn promote_retained(
        ledger: &ResourceLedger,
        volume: &VolumeHandle,
    ) -> Result<(), InitError<B::Error>> {
        // From here the volume is the user's cache: it must survive cleanup.
        // The promotion must reach the journal before cleanup can delete an
        // `Owned` volume, so a persistence failure stops here rather than
        // risking a later recovery deleting the formatted cache.
        match ledger.promote(
            ResourceKind::InstanceVolume,
            &volume.id,
            Disposition::Retained,
        ) {
            Ok(()) => {}
            Err(LedgerError::Persist { ref message }) => {
                // The journal still records the volume as owned, so letting
                // recovery replay it would delete the formatted cache. Report
                // the ledger failure unwrapped; `finish_success` runs helper
                // cleanup with the in-memory disposition still `Retained` and
                // attaches the retained-volume note exactly once.
                return Err(InitError::Ledger(format!(
                    "the ledger could not record the retention: {message}"
                )));
            }
            Err(LedgerError::NotRecorded { .. }) => ledger
                .record(
                    ResourceRef::instance_volume(&volume.id, &volume.zone),
                    Disposition::Retained,
                )
                .map_err(|error| {
                    InitError::Ledger(format!(
                        "the ledger could not record the retention: {message}",
                        message = error.message
                    ))
                })?,
        }
        if ledger
            .find(ResourceKind::InstanceVolume, &volume.id)
            .is_some_and(|entry| entry.disposition == Disposition::Owned)
        {
            // A durable `record` must have replaced the entry before it
            // reported success; keep the guard so a regression cannot leave a
            // formatted volume marked for deletion.
            return Err(InitError::Ledger(String::from(
                "the ledger still records the volume as owned",
            )));
        }
        Ok(())
    }

    /// Cleans up helper resources when the volume's retention could not be
    /// recorded durably.
    ///
    /// The in-memory disposition is `Retained`, so cleanup preserves and
    /// detaches the volume while removing the formatter instance and its
    /// resources. The journal is then removed: its durable record still marks
    /// the volume as owned, and leaving it would let `mriya recover` delete the
    /// formatted cache.
    pub(super) async fn finish_unrecorded_retention(
        &self,
        context: &InitContext<'_>,
        volume: &VolumeHandle,
        error: InitError<B::Error>,
    ) -> InitError<B::Error> {
        let mut note = format!(
            "{retained}; {state}",
            retained = retained_note(&volume.id),
            state = render_init_recovery(&InitRecovery::JournalRemovedForRetention)
        );
        match self.cleanup_retained(context).await {
            Ok(warnings) => {
                if context.ledger.journal_path().is_some()
                    && context.ledger.clear_journal() != Ok(ClearOutcome::Cleared)
                {
                    note = format!(
                        "{retained}; {state}",
                        retained = retained_note(&volume.id),
                        state = render_init_recovery(&InitRecovery::JournalStillRecordsOwned {
                            journal: context.ledger.journal_path(),
                        })
                    );
                }
                for warning in warnings {
                    note.push_str("; note: ");
                    note.push_str(&warning);
                }
                after_volume(error, volume, note, None)
            }
            Err(stop) => {
                let (cleanup_note, cleanup_failure) =
                    incomplete_cleanup_note(context, volume, stop);
                after_volume(error, volume, cleanup_note, cleanup_failure)
            }
        }
    }

    /// Runs the ownership-aware cleanup and keeps the warnings it reports.
    ///
    /// The cause stays unwrapped so the caller can attach the retained-volume
    /// note once and keep the typed failure.
    pub(super) async fn cleanup_retained(
        &self,
        context: &InitContext<'_>,
    ) -> Result<Vec<String>, CleanupStop> {
        let mut warnings = Vec::new();
        match self.cleanup(context.ledger, context.cancellation).await {
            CleanupOutcome::Completed(report) => warnings.extend(report.warnings),
            CleanupOutcome::Failed(failure) => return Err(CleanupStop::Failed(failure)),
            CleanupOutcome::Interrupted => return Err(CleanupStop::Interrupted),
        }
        Ok(warnings)
    }

    /// Reports a signal that arrived while cleanup ran; the volume is retained,
    /// so its identifier is still written first.
    pub(super) fn cancelled_after_cleanup(
        &self,
        context: &InitContext<'_>,
        volume: &VolumeHandle,
        signal: Signal,
    ) -> InitError<B::Error> {
        let InitContext {
            request, ledger, ..
        } = *context;
        let written = self
            .config_writer
            .write_volume_id(&volume.id, request.overwrite_existing_volume_id);
        let journal = match &written {
            Ok(_) => match ledger.clear_journal() {
                Ok(ClearOutcome::Cleared) => None,
                Ok(ClearOutcome::KeptUnknownOutcome) | Err(_) => ledger.journal_path(),
            },
            Err(_) => ledger.journal_path(),
        };
        InitError::Cancelled {
            message: format!(
                "{} received during cleanup; the volume {volume_id} is retained{written}",
                signal.as_str(),
                volume_id = volume.id,
                written = match written {
                    Ok(path) => format!(" and recorded in {path}"),
                    Err(error) => format!(", but recording it failed: {error}"),
                }
            ),
            signal,
            cleanup: None,
            recovery: journal
                .map(|reference| InitRecovery::KeptAfterRetention { journal: reference }),
        }
    }

    /// Writes the retained volume identifier unless a signal interrupted the
    /// initialization during cleanup.
    pub(super) fn write_retained(
        &self,
        context: &InitContext<'_>,
        volume: &VolumeHandle,
        mut warnings: Vec<String>,
    ) -> Result<InitOutcome, InitError<B::Error>> {
        let InitContext {
            request,
            ledger,
            cancellation,
        } = *context;
        if let Some(signal) = cancellation.signal() {
            return Err(self.cancelled_after_cleanup(context, volume, signal));
        }
        match self
            .config_writer
            .write_volume_id(&volume.id, request.overwrite_existing_volume_id)
        {
            Ok(config_path) => {
                match ledger.clear_journal() {
                    Ok(ClearOutcome::Cleared) => {}
                    Ok(ClearOutcome::KeptUnknownOutcome) => warnings.push(format!(
                        "an allocation outcome is unknown; kept the recovery journal{note}",
                        note = ledger
                            .journal_path()
                            .map_or_else(String::new, |path| format!(" at {path}"))
                    )),
                    Err(error) => warnings.push(format!(
                        "could not remove the recovery journal{note}: {message}",
                        note = ledger
                            .journal_path()
                            .map_or_else(String::new, |path| format!(" at {path}")),
                        message = error.message
                    )),
                }
                Ok(InitOutcome {
                    volume_id: volume.id.clone(),
                    config_path,
                    warnings,
                })
            }
            Err(error) => Err(after_volume(
                InitError::Config(error),
                volume,
                retained_note(&volume.id),
                None,
            )),
        }
    }
}

#[cfg(test)]
pub(crate) mod tests;
