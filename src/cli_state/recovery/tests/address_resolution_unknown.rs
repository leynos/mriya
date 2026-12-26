//! Replay of journals whose unaccounted address count is unknown.
//!
//! A journal written before per-address entries were recorded carries only the
//! guard flag, so that one flag can stand for several addresses. A malformed
//! create field that is not an array likewise reports an unknown number of
//! addresses. Neither journal may be settled by identifier resolutions; only
//! the operator's confirmed removal clears the guard.

use std::sync::PoisonError;

use camino::Utf8PathBuf;
use cap_std::{ambient_authority, fs_utf8::Dir};
use mriya::{
    AllocationScope,
    AllocationTag,
    Disposition,
    JournalRecord,
    JournalStore,
    ResourceRef,
    ownership::{LedgerEntry, UnaccountedPublicAddress},
    presentation::recovery::render_kept_reason,
    recovery::{JournalEntry, JournalUnaccountedAddress},
};
use tempfile::TempDir;

use super::{
    ReplayStep,
    address_resolution::{CapturingCleanup, observed, replay_with},
    journal_store,
};
use crate::cli::UnaccountedAddressResolution;

/// Writes a journal carrying a server and two borrowed addresses with
/// `unaccounted` entries and the guard set.
fn write_unknown_journal(
    store: &JournalStore,
    unaccounted: Vec<JournalUnaccountedAddress>,
) -> (AllocationTag, Utf8PathBuf) {
    let tag = AllocationTag::generate();
    let entries = [
        LedgerEntry::new(ResourceRef::server("srv-1", "fr-par-1"), Disposition::Owned),
        LedgerEntry::new(
            ResourceRef::public_ip("ip-orphan", "fr-par-1", false),
            Disposition::Borrowed,
        ),
        LedgerEntry::new(
            ResourceRef::public_ip("ip-second", "fr-par-1", false),
            Disposition::Borrowed,
        ),
    ];
    let record = JournalRecord {
        version: 1,
        allocation: tag.clone().into(),
        scope: AllocationScope::new("fr-par-1", "project").into(),
        entries: entries.iter().map(JournalEntry::from).collect(),
        outcome_unknown: true,
        pending_create: None,
        format_pending: false,
        format_pending_volume: None,
        reported_root_id: None,
        attachment_uncertain: None,
        root_unproven: false,
        public_addresses_unaccounted: true,
        unaccounted_public_addresses: unaccounted,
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

/// Removes the recorded owner so a later replay sees an abandoned journal.
fn clear_journal_owner(path: &camino::Utf8Path) {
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
    let contents = dir
        .read_to_string(name)
        .expect("the journal must be readable");
    let mut value: serde_json::Value =
        serde_json::from_str(&contents).expect("the journal is JSON");
    value
        .as_object_mut()
        .expect("the journal is an object")
        .remove("owner");
    dir.write(
        name,
        serde_json::to_string(&value).expect("the journal encodes"),
    )
    .expect("the journal must be rewritten");
}

/// Asserts the replay kept the journal without running cleanup.
fn assert_kept_unknown(
    reason: &mriya::recovery::KeptReason,
    cleanup: &CapturingCleanup,
    path: &camino::Utf8Path,
) {
    let rendered = render_kept_reason(reason);
    assert!(
        rendered.contains("unknown number"),
        "the refusal must explain the unknown count: {rendered}"
    );
    assert!(path.exists(), "the journal must remain after the refusal");
    assert!(
        cleanup
            .observed
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .is_none(),
        "cleanup must not run while the address count is unknown"
    );
}

/// Asserts confirmed removal cleared the guard and left both addresses
/// borrowed, so cleanup deletes neither unproven address.
fn assert_settled_removal(observed: &super::address_resolution::Observed) {
    assert!(!observed.unaccounted, "the guard must clear");
    assert!(!observed.unknown, "the unknown outcome must clear");
    assert_eq!(observed.remaining, Vec::new());
    assert_eq!(observed.orphan, Some(Disposition::Borrowed));
    assert_eq!(observed.second, Some(Disposition::Borrowed));
}

#[tokio::test]
async fn a_guard_only_journal_with_two_addresses_needs_confirmed_removal() {
    let temp = TempDir::new().expect("a temporary directory must be created");
    let store = journal_store(&temp);
    // The previous journal shape omits `unaccounted_public_addresses`.
    let (tag, path) = write_unknown_journal(&store, Vec::new());
    let cleanup = CapturingCleanup::new();
    let resolutions = vec![
        (
            tag.clone(),
            UnaccountedAddressResolution::AddressId(String::from("ip-orphan")),
        ),
        (
            tag.clone(),
            UnaccountedAddressResolution::AddressId(String::from("ip-second")),
        ),
    ];

    let step = replay_with(&store, &cleanup, &path, &resolutions).await;

    match &step {
        ReplayStep::Kept(reason) => assert_kept_unknown(reason, &cleanup, &path),
        ReplayStep::Settled | ReplayStep::Skipped | ReplayStep::Interrupted(_) => {
            panic!("a guard-only journal must not settle on identifiers")
        }
    }
    let record = store.load(&path).expect("the kept journal still loads");
    let kept = record.into_snapshot();
    assert!(kept.public_addresses_unaccounted);
    assert!(kept.outcome_unknown);
    assert_eq!(
        kept.unaccounted_public_addresses,
        vec![UnaccountedPublicAddress::unknown_count()]
    );
    for id in ["ip-orphan", "ip-second"] {
        assert_eq!(
            kept.entries
                .iter()
                .find(|entry| entry.resource.id() == id)
                .map(|entry| entry.disposition),
            Some(Disposition::Borrowed),
            "the unresolved address {id} must stay borrowed"
        );
    }

    clear_journal_owner(&path);
    let removal_cleanup = CapturingCleanup::new();
    let removal = vec![(tag, UnaccountedAddressResolution::Removed)];
    let second = replay_with(&store, &removal_cleanup, &path, &removal).await;

    assert!(
        matches!(second, ReplayStep::Settled),
        "confirmed removal must settle the guard-only journal"
    );
    assert!(!path.exists(), "the settled journal must be removed");
    assert_settled_removal(&observed(&removal_cleanup));
}

#[tokio::test]
async fn a_malformed_address_field_journal_needs_confirmed_removal() {
    let temp = TempDir::new().expect("a temporary directory must be created");
    let store = journal_store(&temp);
    let (tag, path) = write_unknown_journal(&store, vec![JournalUnaccountedAddress::UnknownCount]);
    let cleanup = CapturingCleanup::new();
    let resolutions = vec![(
        tag,
        UnaccountedAddressResolution::AddressId(String::from("ip-orphan")),
    )];

    let step = replay_with(&store, &cleanup, &path, &resolutions).await;

    match &step {
        ReplayStep::Kept(reason) => assert_kept_unknown(reason, &cleanup, &path),
        ReplayStep::Settled | ReplayStep::Skipped | ReplayStep::Interrupted(_) => {
            panic!("a malformed non-array field must not settle on one identifier")
        }
    }
}

#[tokio::test]
async fn a_previously_recorded_unidentified_entry_needs_confirmed_removal() {
    let temp = TempDir::new().expect("a temporary directory must be created");
    let store = journal_store(&temp);
    // An earlier build recorded a malformed non-array `public_ips` field as a
    // single unidentified entry, so it may conceal several addresses.
    let (tag, path) = write_unknown_journal(&store, vec![JournalUnaccountedAddress::Unidentified]);
    let cleanup = CapturingCleanup::new();
    let resolutions = vec![(
        tag.clone(),
        UnaccountedAddressResolution::AddressId(String::from("ip-orphan")),
    )];

    let step = replay_with(&store, &cleanup, &path, &resolutions).await;

    match &step {
        ReplayStep::Kept(reason) => assert_kept_unknown(reason, &cleanup, &path),
        ReplayStep::Settled | ReplayStep::Skipped | ReplayStep::Interrupted(_) => {
            panic!("a previously recorded unidentified entry must not settle on one identifier")
        }
    }
    let record = store.load(&path).expect("the kept journal still loads");
    assert_eq!(
        record.into_snapshot().unaccounted_public_addresses,
        vec![UnaccountedPublicAddress::unknown_count()],
        "the restored unidentified entry must become an unknown count"
    );

    clear_journal_owner(&path);
    let removal_cleanup = CapturingCleanup::new();
    let removal = vec![(tag, UnaccountedAddressResolution::Removed)];
    let second = replay_with(&store, &removal_cleanup, &path, &removal).await;

    assert!(
        matches!(second, ReplayStep::Settled),
        "confirmed removal must settle the migrated journal"
    );
    assert_settled_removal(&observed(&removal_cleanup));
}
