//! Operator resolutions for a journal reporting an unaccounted public address.
//!
//! Each case writes a real journal, replays it through the production engine,
//! and captures the ledger state cleanup would see. A verified address or
//! confirmed removal must clear the guard and settle the journal in one pass,
//! while a journal without a resolution keeps the guard for cleanup.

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
    ResourceKind,
    ResourceLedger,
    ResourceRef,
    backend::BackendFuture,
    ownership::{LedgerEntry, UnaccountedPublicAddress},
    presentation::recovery::render_kept_reason,
    recovery::JournalEntry,
};
use tempfile::TempDir;

use super::{FakeVolumeId, Recovery, ReplayStep, journal_store};
use crate::cli::UnaccountedAddressResolution;

/// What cleanup observed in the ledger it was handed.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct Observed {
    /// Whether the public-address guard was still set.
    pub(super) unaccounted: bool,
    /// Whether the unknown-outcome flag was still set.
    pub(super) unknown: bool,
    /// Disposition recorded for `ip-orphan`, when present.
    pub(super) orphan: Option<Disposition>,
    /// Whether `ip-orphan` was recorded dynamic.
    pub(super) orphan_dynamic: Option<bool>,
    /// Disposition recorded for `ip-second`, when present.
    pub(super) second: Option<Disposition>,
    /// Whether `ip-second` was recorded dynamic.
    pub(super) second_dynamic: Option<bool>,
    /// Unaccounted addresses still listed in the ledger.
    pub(super) remaining: Vec<UnaccountedPublicAddress>,
}

/// Cleanup port that captures the ledger state and verifies cleanly.
pub(super) struct CapturingCleanup {
    /// State observed when cleanup ran, if it ran.
    pub(super) observed: Arc<Mutex<Option<Observed>>>,
}

impl CapturingCleanup {
    /// Builds a port whose observation slot starts empty.
    pub(super) fn new() -> Self {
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
        let orphan = ledger.find(ResourceKind::PublicIp, "ip-orphan");
        let second = ledger.find(ResourceKind::PublicIp, "ip-second");
        let observed = Observed {
            unaccounted: ledger.has_unaccounted_public_addresses(),
            unknown: ledger.has_unknown_outcome(),
            orphan: orphan.as_ref().map(|entry| entry.disposition),
            orphan_dynamic: orphan
                .as_ref()
                .and_then(|entry| entry.resource.ip_dynamic()),
            second: second.as_ref().map(|entry| entry.disposition),
            second_dynamic: second
                .as_ref()
                .and_then(|entry| entry.resource.ip_dynamic()),
            remaining: ledger.unaccounted_public_addresses(),
        };
        *self.observed.lock().unwrap_or_else(PoisonError::into_inner) = Some(observed);
        Box::pin(async { Ok(CleanupReport::default()) })
    }
}

/// Writes a journal carrying an owned server and the public-address guard.
fn write_guarded_journal(store: &JournalStore) -> (AllocationTag, Utf8PathBuf) {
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
        reported_root_id: None,
        attachment_uncertain: None,
        root_unproven: false,
        public_addresses_unaccounted: true,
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

/// Runs one replay with the supplied address resolutions.
pub(super) async fn replay_with(
    store: &JournalStore,
    cleanup: &CapturingCleanup,
    path: &camino::Utf8Path,
    resolutions: &[(AllocationTag, UnaccountedAddressResolution)],
) -> ReplayStep {
    let config = FakeVolumeId::none();
    let recovery: Recovery<'_, CapturingCleanup, FakeVolumeId> = Recovery {
        store,
        backend: cleanup,
        config: &config,
        configured: None,
        force: true,
        identity: &mriya::recovery::AmbientIdentity,
        root_resolutions: &[],
        address_resolutions: resolutions,
    };
    recovery
        .replay_path(path, &Cancellation::never())
        .await
        .step
}

/// Returns the captured observation, failing clearly when cleanup did not run.
pub(super) fn observed(cleanup: &CapturingCleanup) -> Observed {
    cleanup
        .observed
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .clone()
        .expect("cleanup must have run")
}

#[tokio::test]
async fn a_guard_only_journal_refuses_one_identifier_and_keeps_the_guard() {
    let temp = TempDir::new().expect("a temporary directory must be created");
    let store = journal_store(&temp);
    let (tag, path) = write_guarded_journal(&store);
    let cleanup = CapturingCleanup::new();
    let resolutions = vec![(
        tag,
        UnaccountedAddressResolution::AddressId(String::from("ip-orphan")),
    )];

    let step = replay_with(&store, &cleanup, &path, &resolutions).await;

    match &step {
        ReplayStep::Kept(reason) => {
            let rendered = render_kept_reason(reason);
            assert!(
                rendered.contains("unknown"),
                "a guard-only journal cannot be settled by one identifier: {rendered}"
            );
        }
        ReplayStep::Settled | ReplayStep::Skipped | ReplayStep::Interrupted(_) => {
            panic!("an unknown address count must keep the journal for this pass")
        }
    }
    assert!(
        path.exists(),
        "the journal must remain while the address count is unknown"
    );
    assert!(
        cleanup
            .observed
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .is_none(),
        "cleanup must not run when the resolution is refused"
    );
    let record = store.load(&path).expect("the kept journal still loads");
    assert_eq!(
        record.into_snapshot().unaccounted_public_addresses,
        vec![UnaccountedPublicAddress::unknown_count()],
        "the guard-only journal must keep the unknown count, not assume one address"
    );
}

#[tokio::test]
async fn a_confirmed_removal_clears_the_guard_and_settles_the_journal() {
    let temp = TempDir::new().expect("a temporary directory must be created");
    let store = journal_store(&temp);
    let (tag, path) = write_guarded_journal(&store);
    let cleanup = CapturingCleanup::new();
    let resolutions = vec![(tag, UnaccountedAddressResolution::Removed)];

    let step = replay_with(&store, &cleanup, &path, &resolutions).await;

    assert!(
        matches!(step, ReplayStep::Settled),
        "a resolved journal must settle"
    );
    assert!(!path.exists(), "a settled journal must be removed");
    assert_eq!(
        observed(&cleanup),
        Observed {
            unaccounted: false,
            unknown: false,
            orphan: None,
            orphan_dynamic: None,
            second: None,
            second_dynamic: None,
            remaining: Vec::new(),
        }
    );
}

#[tokio::test]
async fn without_a_resolution_cleanup_still_sees_the_guard() {
    let temp = TempDir::new().expect("a temporary directory must be created");
    let store = journal_store(&temp);
    let (_tag, path) = write_guarded_journal(&store);
    let cleanup = CapturingCleanup::new();

    let step = replay_with(&store, &cleanup, &path, &[]).await;

    match &step {
        ReplayStep::Kept(reason) => {
            let rendered = render_kept_reason(reason);
            assert!(
                rendered.contains("unknown"),
                "an unresolved address guard keeps the journal for this pass: {rendered}"
            );
        }
        ReplayStep::Settled | ReplayStep::Skipped | ReplayStep::Interrupted(_) => {
            panic!("the unresolved guard must keep the journal for this pass")
        }
    }
    assert_eq!(
        observed(&cleanup),
        Observed {
            unaccounted: true,
            unknown: true,
            orphan: None,
            orphan_dynamic: None,
            second: None,
            second_dynamic: None,
            remaining: vec![UnaccountedPublicAddress::unknown_count()],
        },
        "without an operator resolution the guard must reach cleanup intact"
    );
}
