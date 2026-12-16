//! Journal replay engine for `mriya recover`.
//!
//! The engine claims one journal, checks that its recorded owner permits
//! replay, runs ownership-aware cleanup through an injectable port, and settles
//! the journal only when cleanup verified its postconditions and every retained
//! volume is still recorded in the effective configuration. Cleanup and the
//! configuration read are ports so tests can script both without a provider or
//! a real configuration file; production wires in `ScalewayBackend` and
//! `LiveVolumeId`.

use std::io::Write;

use camino::Utf8Path;
use mriya::{
    AllocationTag,
    Backend,
    Cancellation,
    CleanupFailure,
    CleanupReport,
    JournalStore,
    ResourceLedger,
    ScalewayBackend,
    ScalewayConfig,
    Signal,
    backend::BackendFuture,
};

use super::{preserve_formatted_volume, retain_configured_volume};

mod permission;
mod report;
mod settlement;

#[cfg(test)]
mod tests;

pub(super) use permission::{ReplayPermission, ownerless_journal_diagnostic, replay_permission};
use report::{report_recovered, report_settlement};
use settlement::Settlement;

/// Cleanup operation replayed for one journal.
///
/// Recovery depends on this port rather than on [`ScalewayBackend`] directly,
/// so a test can script a verified cleanup, a failure, or one that never
/// finishes. Production uses the backend's ownership-aware cleanup.
pub(super) trait JournalCleanup {
    /// Removes every owned resource and verifies the resulting state.
    fn cleanup<'a>(
        &'a self,
        ledger: &'a ResourceLedger,
    ) -> BackendFuture<'a, CleanupReport, CleanupFailure>;
}

impl JournalCleanup for ScalewayBackend {
    fn cleanup<'a>(
        &'a self,
        ledger: &'a ResourceLedger,
    ) -> BackendFuture<'a, CleanupReport, CleanupFailure> {
        Box::pin(async move { Backend::cleanup(self, ledger).await })
    }
}

/// Fresh read of the cache volume the run would select.
///
/// Settlement must not use the value captured at command start: the operator
/// may record the retained volume while cleanup runs. A fresh read sees that
/// write; an error means the value cannot be verified, which keeps the journal.
pub(super) trait EffectiveVolumeId {
    /// Returns the effective configured volume identifier, if any.
    ///
    /// # Errors
    ///
    /// Returns a human-readable message when configuration cannot be read or
    /// parsed.
    fn effective_volume_id(&self) -> Result<Option<String>, String>;
}

/// Production reader: merged environment and file configuration.
pub(super) struct LiveVolumeId;

impl EffectiveVolumeId for LiveVolumeId {
    fn effective_volume_id(&self) -> Result<Option<String>, String> {
        ScalewayConfig::load_without_cli_args()
            .map(|config| config.default_volume_id)
            .map_err(|error| error.to_string())
    }
}

/// State shared by every journal replay in one command.
pub(super) struct Recovery<
    'a,
    B: JournalCleanup = ScalewayBackend,
    C: EffectiveVolumeId = LiveVolumeId,
> {
    /// Journals to open and remove.
    pub(super) store: &'a JournalStore,
    /// Port that performs the ownership-aware cleanup.
    pub(super) backend: &'a B,
    /// Port that reads the effective configured cache volume.
    pub(super) config: &'a C,
    /// Cache volume identifier captured at command start.
    ///
    /// Used only to preserve a volume before cleanup; settlement never trusts
    /// it, because the operator may have removed the setting since.
    pub(super) configured: Option<&'a str>,
    /// Whether to replay a journal whose owning process could not be
    /// identified.
    pub(super) force: bool,
}

/// Outcome of one journal's claim, owner check, and replay.
pub(super) enum ReplayStep {
    /// The journal was replayed and removed.
    Settled,
    /// The journal was skipped because another process owns it.
    Skipped,
    /// The journal remains, with the reason it must stay.
    Kept(String),
    /// A signal stopped the replay.
    Interrupted(Signal),
}

impl<B: JournalCleanup, C: EffectiveVolumeId> Recovery<'_, B, C> {
    /// Claims, checks, and replays one journal.
    pub(super) async fn replay_path(
        &self,
        path: &Utf8Path,
        cancellation: &Cancellation,
        stdout: &mut impl Write,
    ) -> ReplayStep {
        // The claim is acquired before the owner check: it excludes a second
        // recover process for the whole check-and-replay window, which a plain
        // re-read cannot do.
        let claim = match self.store.claim(path) {
            Ok(Some(claim)) => claim,
            Ok(None) => {
                writeln!(stdout, "skipping {path}: another recovery holds its claim").ok();
                return ReplayStep::Skipped;
            }
            Err(error) => {
                return ReplayStep::Kept(format!("the claim could not be taken: {error}"));
            }
        };
        let step = match self.store.load(path) {
            Ok(record) => match replay_permission(record.owner, self.force) {
                ReplayPermission::Live => {
                    writeln!(stdout, "skipping {path}: its owning run is still alive").ok();
                    ReplayStep::Skipped
                }
                ReplayPermission::Unidentified => {
                    let diagnostic = ownerless_journal_diagnostic(path);
                    writeln!(stdout, "{diagnostic}").ok();
                    ReplayStep::Kept(String::from(
                        "the owning process could not be identified; rerun `mriya recover \
                         --force` once no run is active",
                    ))
                }
                ReplayPermission::Allowed => match self.replay(path, cancellation, stdout).await {
                    ReplayOutcome::Settled => ReplayStep::Settled,
                    ReplayOutcome::Kept(reason) => ReplayStep::Kept(reason),
                    ReplayOutcome::Interrupted(signal) => ReplayStep::Interrupted(signal),
                },
            },
            Err(error) => ReplayStep::Kept(format!("could not read {path}: {error}")),
        };
        drop(claim);
        step
    }
}

/// The journal being replayed: its tag and its ownership ledger.
#[derive(Clone, Copy)]
struct ReplayTarget<'a> {
    /// Allocation tag of the journal, used in diagnostics.
    tag: &'a AllocationTag,
    /// Resources the journal recorded.
    ledger: &'a ResourceLedger,
}

/// Result of replaying one journal.
enum ReplayOutcome {
    /// Cleanup verified every postcondition and the journal is removed.
    Settled,
    /// The journal remains, with the reason it must stay.
    Kept(String),
    /// A signal stopped the replay; the journal remains and the process exits
    /// with the signal's status.
    Interrupted(Signal),
}

impl<B: JournalCleanup, C: EffectiveVolumeId> Recovery<'_, B, C> {
    /// Replays one journal, keeping it when cleanup cannot be verified.
    ///
    /// A second signal stops the replay: cleanup is dropped mid-flight and the
    /// journal is kept, so the run that is being interrupted can be finished
    /// later by `mriya recover` rather than half-cleaned now.
    async fn replay(
        &self,
        path: &Utf8Path,
        cancellation: &Cancellation,
        stdout: &mut impl Write,
    ) -> ReplayOutcome {
        let (tag, ledger, warnings) = match self.open_replay_ledger(path) {
            Ok(opened) => opened,
            Err(outcome) => return outcome,
        };
        for warning in &warnings {
            writeln!(stdout, "warning: {warning}").ok();
        }
        let target = ReplayTarget {
            tag: &tag,
            ledger: &ledger,
        };
        let report = match self.verified_cleanup(target, cancellation, stdout).await {
            Ok(report) => report,
            Err(outcome) => return outcome,
        };
        // A retention that could not be written leaves the journal describing
        // a preserved volume as owned, so it must not be settled away even if
        // the in-memory settlement would otherwise remove it. The typed
        // settlement carries the reason the adapter renders.
        let settlement = if warnings.is_empty() {
            self.settle(&ledger)
        } else {
            Settlement::kept_retention_unwritable()
        };
        report_recovered(stdout, &tag, &report, &ledger);
        report_settlement(stdout, &settlement);
        settlement.into_replay_outcome()
    }

    /// Opens one journal and applies the in-memory preservation policy.
    ///
    /// A configured cache volume must never be deleted, even when a failed
    /// retention write left the journal describing it as owned. The
    /// command-start value is only a fallback here: preserving too much is
    /// safe, and settlement still decides from a fresh read.
    ///
    /// A promotion that cannot be written does not stop the replay: the
    /// volume is preserved in memory, so cleanup detaches it, but the journal
    /// still describes it as owned. Its warning is carried into the replay's
    /// output so the operator knows the on-disk record is stale.
    fn open_replay_ledger(
        &self,
        path: &Utf8Path,
    ) -> Result<(AllocationTag, ResourceLedger, Vec<String>), ReplayOutcome> {
        let Ok((record, sink)) = self.store.open(path) else {
            return Err(ReplayOutcome::Kept(String::from(
                "the journal could not be opened",
            )));
        };
        let tag = record.allocation.clone();
        let ledger = match record.restore_ledger(sink) {
            Ok(ledger) => ledger,
            Err(error) => {
                return Err(ReplayOutcome::Kept(format!(
                    "the journal could not be re-persisted: {error}"
                )));
            }
        };
        let warnings = retain_configured_volume(&ledger, self.preservation_configured().as_deref());
        preserve_formatted_volume(&ledger);
        Ok((tag, ledger, warnings))
    }

    /// Returns the value used only to preserve volumes before cleanup.
    fn preservation_configured(&self) -> Option<String> {
        self.config
            .effective_volume_id()
            .ok()
            .flatten()
            .or_else(|| self.configured.map(str::to_owned))
    }

    /// Runs ownership-aware cleanup, keeping the journal when it cannot verify.
    ///
    /// The first signal is handled between journals; only a second signal
    /// stops cleanup that has already started, so a replay is not abandoned
    /// half-way through.
    async fn verified_cleanup(
        &self,
        target: ReplayTarget<'_>,
        cancellation: &Cancellation,
        stdout: &mut impl Write,
    ) -> Result<CleanupReport, ReplayOutcome> {
        let ReplayTarget { tag, ledger } = target;
        let cleanup = tokio::select! {
            result = self.backend.cleanup(ledger) => result,
            () = cancellation.repeated() => {
                return Err(ReplayOutcome::Interrupted(
                    cancellation.signal().unwrap_or(Signal::Interrupt),
                ));
            }
        };
        cleanup.map_err(|failure| {
            writeln!(stdout, "recovery of {tag} failed: {failure}").ok();
            ReplayOutcome::Kept(String::from("cleanup could not verify every resource"))
        })
    }
}
