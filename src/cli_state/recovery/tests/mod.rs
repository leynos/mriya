//! Shared fixtures for the replay-engine tests.
//!
//! Each test drives [`Recovery::replay_path`] against a real journal in a
//! temporary state directory. Cleanup and the effective configuration are
//! scripted through the engine's ports, so the decisions under test are the
//! production ones and no provider is contacted.

use std::{
    collections::VecDeque,
    sync::{Mutex, PoisonError},
};

use camino::{Utf8Path, Utf8PathBuf};
use cap_std::{ambient_authority, fs_utf8::Dir};
use mriya::{
    AllocationScope,
    AllocationTag,
    Cancellation,
    CleanupFailure,
    CleanupReport,
    Disposition,
    JournalRecord,
    JournalStore,
    ResourceLedger,
    ResourceRef,
    backend::BackendFuture,
    ownership::LedgerEntry,
    presentation::recovery::render_recovery_event,
    recovery::ProcessIdentity,
};
use tempfile::TempDir;

use super::{EffectiveVolumeId, JournalCleanup, Recovery, ReplayStep};

mod address_resolution;
mod address_resolution_multi;
mod address_resolution_unknown;
mod engine;
mod failure_paths;
mod root_resolution;

/// One scripted cleanup call.
enum FakeOutcome {
    /// Verified cleanup with this report.
    Report(CleanupReport),
    /// Cleanup that could not verify its postconditions.
    Failure(CleanupFailure),
    /// Cleanup that never finishes, so a repeated cancellation can win.
    Pending,
    /// Verified cleanup that leaves the journal unwritable afterwards.
    BreakJournalAndReport,
}

/// Cleanup port that returns the outcomes a test scripts, in order.
struct FakeCleanup {
    /// Outcomes handed out oldest first.
    outcomes: Mutex<VecDeque<FakeOutcome>>,
}

impl FakeCleanup {
    /// Builds a port that returns `outcomes` in order.
    fn new(outcomes: impl IntoIterator<Item = FakeOutcome>) -> Self {
        Self {
            outcomes: Mutex::new(outcomes.into_iter().collect()),
        }
    }

    /// Builds a port that verifies cleanup and then makes the journal
    /// unwritable, simulating a journal that cannot record its resolution.
    fn breaking_journal() -> Self { Self::new([FakeOutcome::BreakJournalAndReport]) }
}

impl JournalCleanup for FakeCleanup {
    fn cleanup<'a>(
        &'a self,
        ledger: &'a ResourceLedger,
    ) -> BackendFuture<'a, CleanupReport, CleanupFailure> {
        let outcome = self
            .outcomes
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .pop_front()
            .expect("the test must script one cleanup outcome");
        match outcome {
            FakeOutcome::Report(report) => Box::pin(async move { Ok(report) }),
            FakeOutcome::Failure(failure) => Box::pin(async move { Err(failure) }),
            FakeOutcome::Pending => Box::pin(std::future::pending()),
            FakeOutcome::BreakJournalAndReport => {
                if let Some(path) = ledger.journal_path() {
                    break_journal_at(Utf8Path::new(path.as_str()));
                }
                Box::pin(async move { Ok(CleanupReport::default()) })
            }
        }
    }
}

/// Replaces the record path with a directory, so a later atomic write fails.
///
/// A migrated journal stores its record inside a barrier directory, so the
/// blocking directory is created at the record path in that case.
fn break_journal_at(path: &Utf8Path) {
    let (parent, name) = if path.is_dir() {
        (path, "record.json")
    } else {
        (
            path.parent().expect("the journal path has a parent"),
            path.file_name().expect("the journal path has a name"),
        )
    };
    let dir = Dir::open_ambient_dir(parent, ambient_authority())
        .expect("the journal directory must open");
    dir.remove_file(name)
        .expect("the journal file must be removable");
    dir.create_dir(name)
        .expect("the blocking directory must be created");
}

/// Configuration port with one scripted effective value.
struct FakeVolumeId {
    /// Result returned for every fresh read.
    result: Result<Option<String>, String>,
}

impl FakeVolumeId {
    /// Reports `volume_id` as the configured cache.
    fn some(volume_id: &str) -> Self {
        Self {
            result: Ok(Some(volume_id.to_owned())),
        }
    }

    /// Reports that no cache volume is configured.
    fn none() -> Self { Self { result: Ok(None) } }
}

impl EffectiveVolumeId for FakeVolumeId {
    fn effective_volume_id(&self) -> Result<Option<String>, String> { self.result.clone() }
}

/// Returns the journal store beneath a temporary state directory.
fn journal_store(temp: &TempDir) -> JournalStore {
    let base = Utf8PathBuf::from_path_buf(temp.path().to_path_buf())
        .expect("the temporary path must be UTF-8");
    JournalStore::at_root(base.join("mriya").join("runs"))
}

/// Writes one journal with no owner and returns its path.
fn write_journal(
    store: &JournalStore,
    entries: Vec<LedgerEntry>,
    outcome_unknown: bool,
) -> Utf8PathBuf {
    write_journal_owned(store, entries, outcome_unknown, None)
}

/// Writes one journal with `owner` recorded, returning its path.
fn write_journal_owned(
    store: &JournalStore,
    entries: Vec<LedgerEntry>,
    outcome_unknown: bool,
    owner: Option<ProcessIdentity>,
) -> Utf8PathBuf {
    let tag = AllocationTag::generate();
    let record = JournalRecord {
        version: 1,
        allocation: tag.clone().into(),
        scope: AllocationScope::new("fr-par-1", "project").into(),
        entries: entries
            .into_iter()
            .map(|entry| mriya::recovery::JournalEntry::from(&entry))
            .collect(),
        outcome_unknown,
        pending_create: None,
        format_pending: false,
        format_pending_volume: None,
        reported_root_id: None,
        attachment_uncertain: None,
        root_unproven: false,
        public_addresses_unaccounted: false,
        unaccounted_public_addresses: Vec::new(),
        owner,
    };
    let path = store.journal_path(&tag);
    let parent = path.parent().expect("the journal path has a parent");
    Dir::create_ambient_dir_all(parent, ambient_authority())
        .expect("the journal directory must be created");
    let dir = Dir::open_ambient_dir(parent, ambient_authority())
        .expect("the journal directory must open");
    let contents = serde_json::to_string(&record).expect("the journal record must serialize");
    dir.write(
        path.file_name().expect("the journal path has a name"),
        contents,
    )
    .expect("the journal must be written");
    path
}

/// Renders replay events the way the presentation boundary does.
fn render_events(events: &[mriya::recovery::RecoveryEvent]) -> String {
    events.iter().map(render_recovery_event).collect::<String>()
}

/// Runs one replay with the given ports and returns its step and rendered output.
async fn replay(
    store: &JournalStore,
    backend: &FakeCleanup,
    config: &FakeVolumeId,
    path: &Utf8Path,
) -> (ReplayStep, String) {
    let recovery: Recovery<'_, FakeCleanup, FakeVolumeId> = Recovery {
        store,
        backend,
        config,
        configured: None,
        force: true,
        identity: &mriya::recovery::AmbientIdentity,
        root_resolutions: &[],
        address_resolutions: &[],
    };
    let result = recovery.replay_path(path, &Cancellation::never()).await;
    let rendered = render_events(&result.events);
    (result.step, rendered)
}

/// Returns a ledger entry for one instance volume.
fn volume_entry(volume_id: &str, disposition: Disposition) -> LedgerEntry {
    LedgerEntry::new(
        ResourceRef::instance_volume(volume_id, "fr-par-1"),
        disposition,
    )
}
