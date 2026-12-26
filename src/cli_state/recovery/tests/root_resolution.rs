//! Operator resolutions for an unproven create-time root during replay.
//!
//! Each case writes a real journal, replays it through the production engine,
//! and captures the ledger state cleanup would see. A valid resolution must
//! clear the guard and settle the journal in one pass; a contradictory one
//! must keep the journal without running cleanup.

use std::sync::{Arc, Mutex, PoisonError};

use camino::Utf8PathBuf;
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
    recovery::{JournalEntry, KeptReason, ResolutionFailure},
};
use tempfile::TempDir;

use super::{FakeVolumeId, Recovery, ReplayStep, journal_store};
use crate::cli::UnprovenRootResolution;

/// What cleanup observed in the ledger it was handed.
#[derive(Clone, Debug, Eq, PartialEq)]
struct Observed {
    /// Reported create-time root identifier in the ledger.
    reported_root: Option<String>,
    /// Whether the unproven-root marker was still set.
    unproven: bool,
    /// Whether the unknown-outcome flag was still set.
    unknown: bool,
}

/// Cleanup port that captures the ledger state and verifies cleanly.
struct CapturingCleanup {
    /// State observed when cleanup ran, if it ran.
    observed: Arc<Mutex<Option<Observed>>>,
}

impl CapturingCleanup {
    /// Builds a port whose observation slot starts empty.
    fn new() -> Self {
        Self {
            observed: Arc::new(Mutex::new(None)),
        }
    }
}

impl super::super::JournalCleanup for CapturingCleanup {
    fn cleanup<'a>(
        &'a self,
        ledger: &'a ResourceLedger,
    ) -> BackendFuture<'a, CleanupReport, CleanupFailure> {
        let observed = Observed {
            reported_root: ledger.reported_root_id(),
            unproven: ledger.has_unproven_root(),
            unknown: ledger.has_unknown_outcome(),
        };
        *self.observed.lock().unwrap_or_else(PoisonError::into_inner) = Some(observed);
        Box::pin(async { Ok(CleanupReport::default()) })
    }
}

/// Writes a journal carrying an owned server and the unproven-root marker.
fn write_unproven_journal(
    store: &JournalStore,
    reported_root_id: Option<&str>,
) -> (AllocationTag, Utf8PathBuf) {
    let tag = AllocationTag::generate();
    let entry = LedgerEntry::new(ResourceRef::server("srv-1", "fr-par-1"), Disposition::Owned);
    let record = JournalRecord {
        version: 1,
        allocation: tag.clone().into(),
        scope: AllocationScope::new("fr-par-1", "project").into(),
        entries: vec![JournalEntry::from(&entry)],
        outcome_unknown: true,
        pending_create: None,
        format_pending: false,
        format_pending_volume: None,
        reported_root_id: reported_root_id.map(str::to_owned),
        attachment_uncertain: None,
        root_unproven: true,
        public_addresses_unaccounted: false,
        unaccounted_public_addresses: Vec::new(),
        owner: None,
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
    (tag, path)
}

/// Runs one replay with the supplied resolutions.
async fn replay_with(
    store: &JournalStore,
    cleanup: &CapturingCleanup,
    path: &camino::Utf8Path,
    resolutions: &[(AllocationTag, UnprovenRootResolution)],
) -> ReplayStep {
    let config = FakeVolumeId::none();
    let recovery: Recovery<'_, CapturingCleanup, FakeVolumeId> = Recovery {
        store,
        backend: cleanup,
        config: &config,
        configured: None,
        force: true,
        identity: &mriya::recovery::AmbientIdentity,
        root_resolutions: resolutions,
        address_resolutions: &[],
    };
    recovery
        .replay_path(path, &Cancellation::never())
        .await
        .step
}

/// Returns the captured observation, failing clearly when cleanup did not run.
fn observed(cleanup: &CapturingCleanup) -> Observed {
    cleanup
        .observed
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .clone()
        .expect("cleanup must have run")
}

#[tokio::test]
async fn a_verified_root_identifier_clears_the_guard_and_settles_the_journal() {
    let temp = TempDir::new().expect("a temporary directory must be created");
    let store = journal_store(&temp);
    let (tag, path) = write_unproven_journal(&store, None);
    let cleanup = CapturingCleanup::new();
    let resolutions = vec![(
        tag,
        UnprovenRootResolution::RootId(String::from("vol-root")),
    )];

    let step = replay_with(&store, &cleanup, &path, &resolutions).await;

    assert!(
        matches!(step, ReplayStep::Settled),
        "a resolved journal must settle"
    );
    assert!(!path.exists(), "a resolved journal must be removed");
    assert_eq!(
        observed(&cleanup),
        Observed {
            reported_root: Some(String::from("vol-root")),
            unproven: false,
            unknown: false,
        }
    );
}

#[tokio::test]
async fn a_confirmed_removal_clears_the_guard_and_settles_the_journal() {
    let temp = TempDir::new().expect("a temporary directory must be created");
    let store = journal_store(&temp);
    let (tag, path) = write_unproven_journal(&store, None);
    let cleanup = CapturingCleanup::new();
    let resolutions = vec![(tag, UnprovenRootResolution::Removed)];

    let step = replay_with(&store, &cleanup, &path, &resolutions).await;

    assert!(
        matches!(step, ReplayStep::Settled),
        "a resolved journal must settle"
    );
    assert!(!path.exists(), "a settled journal must be removed");
    assert_eq!(
        observed(&cleanup),
        Observed {
            reported_root: None,
            unproven: false,
            unknown: false,
        }
    );
}

#[tokio::test]
async fn a_conflicting_root_resolution_keeps_the_journal_without_cleanup() {
    let temp = TempDir::new().expect("a temporary directory must be created");
    let store = journal_store(&temp);
    let (tag, path) = write_unproven_journal(&store, Some("vol-recorded"));
    let cleanup = CapturingCleanup::new();
    let resolutions = vec![(
        tag,
        UnprovenRootResolution::RootId(String::from("vol-other")),
    )];

    let step = replay_with(&store, &cleanup, &path, &resolutions).await;

    match step {
        ReplayStep::Kept(KeptReason::ResolutionRefused(ResolutionFailure::UnprovenRoot {
            detail,
        })) => {
            assert!(detail.contains("already records root volume"), "{detail}");
        }
        _ => {
            panic!("a conflicting resolution must keep the journal");
        }
    }
    assert!(
        cleanup
            .observed
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .is_none(),
        "cleanup must not run for a refused resolution"
    );
    assert!(path.exists(), "the kept journal must remain on disk");
}
