//! Journal replay for `mriya recover`.
//!
//! This module has three parts, each with one reason to change:
//!
//! - [`command`] is the workflow: resolve the store, build the backend, replay each journal, and
//!   decide the exit status. Its environment, configuration, writer and process identity are
//!   parameters, so the whole workflow can be driven by a test; production constructs them in the
//!   binary entry point.
//! - [`retention`] is the policy that decides which volumes a replay must preserve, and the
//!   effective-value helpers it shares.
//! - the replay engine here claims one journal, checks that its recorded owner permits replay, runs
//!   ownership-aware cleanup through an injectable port, and settles the journal only when cleanup
//!   verified its postconditions and every retained volume is still recorded in the effective
//!   configuration.
//!
//! Cleanup and the configuration read are ports so tests can script both
//! without a provider or a real configuration file; production wires in
//! `ScalewayBackend` and `LiveVolumeId`.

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
    backend::BackendFuture,
    presentation::recovery::{
        render_claim_failure,
        render_cleanup_unverified_reason,
        render_fence_failure,
        render_journal_open_failure,
        render_journal_read_failure,
        render_journal_repersist_failure,
        render_ownerless_diagnostic,
        render_ownerless_keep_reason,
        render_recovered,
        render_recovery_failed,
        render_recovery_warning,
        render_skipped_claim,
        render_skipped_live,
        render_unconfigured_volumes,
    },
    recovery::IdentitySource,
};

mod address_resolution;
mod command;
mod permission;
mod retention;
mod root_resolution;
mod settlement;

#[cfg(test)]
mod tests;

use address_resolution::apply_address_matching;
pub(crate) use command::{RecoverInputs, recover_command};
use permission::{ReplayPermission, replay_permission};
use retention::{configured_volume_id, preserve_formatted_volume, retain_configured_volume};
use root_resolution::apply_matching;
use settlement::Settlement;

use crate::cli::{UnaccountedAddressResolution, UnprovenRootResolution};

/// Writes one pre-rendered operator line to `stdout`.
///
/// The recovery presentation helpers already end their text with a newline;
/// writing the bytes keeps operator wording out of the command modules.
pub(super) fn emit(stdout: &mut impl Write, rendered: &str) {
    stdout.write_all(rendered.as_bytes()).ok();
}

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

/// Loader a fresh configuration read invokes.
///
/// A function pointer rather than a closure so the command's signature stays
/// concrete; the binary supplies `ScalewayConfig::load_without_cli_args`.
pub(super) type ConfigLoader = fn() -> Result<ScalewayConfig, mriya::config::ConfigError>;

/// Production reader: a fresh load of the merged configuration.
///
/// Settlement must see a write the operator made while cleanup ran, so each
/// call invokes the loader rather than returning a value captured at command
/// start. The loader is supplied by the binary entry point, so no seam here
/// constructs an ambient configuration source and a test injects its own.
pub(super) struct LiveVolumeId {
    /// Loader invoked for each fresh read.
    load: ConfigLoader,
}

impl LiveVolumeId {
    /// Builds the reader over a configuration loader.
    pub(super) fn with_loader(load: ConfigLoader) -> Self { Self { load } }
}

impl EffectiveVolumeId for LiveVolumeId {
    fn effective_volume_id(&self) -> Result<Option<String>, String> {
        (self.load)()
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
    /// Source of the identity recorded by a claim and a re-persisted journal.
    ///
    /// Production supplies the ambient process; a test supplies a fixed one,
    /// so no seam reads `/proc` directly.
    pub(super) identity: &'a dyn IdentitySource,
    /// Explicit operator resolutions for journals whose root is unproven.
    pub(super) root_resolutions: &'a [(mriya::AllocationTag, UnprovenRootResolution)],
    /// Explicit operator resolutions for journals reporting an unaccounted
    /// public address.
    pub(super) address_resolutions: &'a [(mriya::AllocationTag, UnaccountedAddressResolution)],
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
    Interrupted(mriya::Signal),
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
        let claim = match self.store.claim_for_replay(path, self.identity, self.force) {
            Ok(Some(claim)) => claim,
            Ok(None) => {
                emit(stdout, &render_skipped_claim(path));
                return ReplayStep::Skipped;
            }
            Err(error) => return ReplayStep::Kept(render_claim_failure(&error)),
        };
        if let Err(error) = claim.verify_legacy_fence() {
            drop(claim);
            return ReplayStep::Kept(render_fence_failure(&error));
        }
        let step = match self.store.load(path) {
            Ok(record) => match replay_permission(record.owner, self.force) {
                ReplayPermission::Live => {
                    emit(stdout, &render_skipped_live(path));
                    ReplayStep::Skipped
                }
                ReplayPermission::Unidentified => {
                    emit(stdout, &render_ownerless_diagnostic(path));
                    ReplayStep::Kept(render_ownerless_keep_reason())
                }
                ReplayPermission::Allowed => match self.replay(path, cancellation, stdout).await {
                    ReplayOutcome::Settled => ReplayStep::Settled,
                    ReplayOutcome::Kept(reason) => ReplayStep::Kept(reason),
                    ReplayOutcome::Interrupted(signal) => ReplayStep::Interrupted(signal),
                },
            },
            Err(error) => ReplayStep::Kept(render_journal_read_failure(path, &error)),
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
    Interrupted(mriya::Signal),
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
            emit(stdout, &render_recovery_warning(warning));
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
        emit(stdout, &render_recovered(&tag, &report, &ledger));
        if let Some(unconfigured) = settlement.unconfigured_volumes() {
            emit(stdout, &render_unconfigured_volumes(unconfigured));
        }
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
        let (record, sink) = match self.store.open(path, self.identity) {
            Ok(opened) => opened,
            Err(error) => {
                return Err(ReplayOutcome::Kept(render_journal_open_failure(&error)));
            }
        };
        let tag: AllocationTag = record.allocation.clone().into();
        let ledger = match record.restore_ledger(sink) {
            Ok(ledger) => ledger,
            Err(error) => {
                return Err(ReplayOutcome::Kept(render_journal_repersist_failure(
                    &error,
                )));
            }
        };
        let warnings = retain_configured_volume(&ledger, self.preservation_configured().as_deref());
        preserve_formatted_volume(&ledger);
        apply_matching(&tag, &ledger, self.root_resolutions).map_err(ReplayOutcome::Kept)?;
        apply_address_matching(&tag, &ledger, self.address_resolutions)
            .map_err(ReplayOutcome::Kept)?;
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
                    cancellation.signal().unwrap_or(mriya::Signal::Interrupt),
                ));
            }
        };
        cleanup.map_err(|failure| {
            emit(stdout, &render_recovery_failed(tag, &failure));
            ReplayOutcome::Kept(render_cleanup_unverified_reason())
        })
    }
}
