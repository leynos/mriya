//! Multi-address operator resolutions for one journal.
//!
//! A single replay can supply several verified identifiers for one tag, each
//! resolving one unaccounted address. These cases pin that the guard stays
//! set while any entry remains, a partial resolution preserves the unresolved
//! borrowed entry, and only the completing pass settles the journal.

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
    address_resolution::{CapturingCleanup, Observed, observed, replay_with},
    journal_store,
};
use crate::cli::UnaccountedAddressResolution;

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
    let object = value.as_object_mut().expect("the journal is an object");
    object.remove("owner");
    dir.write(
        name,
        serde_json::to_string(&value).expect("the journal encodes"),
    )
    .expect("the journal must be rewritten");
}

/// Writes a journal whose guard lists two identified unaccounted addresses.
fn write_two_address_journal(store: &JournalStore) -> (AllocationTag, Utf8PathBuf) {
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
        unaccounted_public_addresses: vec![
            JournalUnaccountedAddress::Identified {
                id: String::from("ip-orphan"),
            },
            JournalUnaccountedAddress::Identified {
                id: String::from("ip-second"),
            },
        ],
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
#[tokio::test]
async fn resolving_every_address_in_one_replay_settles_the_journal() {
    let temp = TempDir::new().expect("a temporary directory must be created");
    let store = journal_store(&temp);
    let (tag, path) = write_two_address_journal(&store);
    let cleanup = CapturingCleanup::new();
    let resolutions = vec![
        (
            tag.clone(),
            UnaccountedAddressResolution::AddressId(String::from("ip-orphan")),
        ),
        (
            tag,
            UnaccountedAddressResolution::AddressId(String::from("ip-second")),
        ),
    ];

    let step = replay_with(&store, &cleanup, &path, &resolutions).await;

    assert!(
        matches!(step, ReplayStep::Settled),
        "a journal whose every address was resolved must settle"
    );
    assert!(!path.exists(), "a settled journal must be removed");
    assert_eq!(
        observed(&cleanup),
        Observed {
            unaccounted: false,
            unknown: false,
            orphan: Some(Disposition::Owned),
            orphan_dynamic: Some(true),
            second: Some(Disposition::Owned),
            second_dynamic: Some(true),
            remaining: Vec::new(),
        }
    );
}

#[tokio::test]
async fn resolving_only_one_of_two_addresses_keeps_the_journal_and_the_borrowed_second() {
    let temp = TempDir::new().expect("a temporary directory must be created");
    let store = journal_store(&temp);
    let (tag, path) = write_two_address_journal(&store);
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
                "the remaining unaccounted address keeps the journal: {rendered}"
            );
        }
        ReplayStep::Settled | ReplayStep::Skipped | ReplayStep::Interrupted(_) => {
            panic!("one unresolved address must keep the journal for this pass")
        }
    }
    assert!(
        path.exists(),
        "the journal must remain while one address is unresolved"
    );
    assert_eq!(
        observed(&cleanup),
        Observed {
            unaccounted: true,
            unknown: true,
            orphan: Some(Disposition::Owned),
            orphan_dynamic: Some(true),
            second: Some(Disposition::Borrowed),
            second_dynamic: Some(false),
            remaining: vec![UnaccountedPublicAddress::identified("ip-second")],
        }
    );
}

#[tokio::test]
async fn a_partial_resolution_can_be_completed_by_a_later_replay() {
    let temp = TempDir::new().expect("a temporary directory must be created");
    let store = journal_store(&temp);
    let (tag, path) = write_two_address_journal(&store);
    let first_cleanup = CapturingCleanup::new();
    let first = vec![(
        tag.clone(),
        UnaccountedAddressResolution::AddressId(String::from("ip-orphan")),
    )];
    let first_step = replay_with(&store, &first_cleanup, &path, &first).await;
    assert!(
        matches!(first_step, ReplayStep::Kept(_)),
        "the first pass must keep the unresolved journal"
    );
    clear_journal_owner(&path);

    let second_cleanup = CapturingCleanup::new();
    let second = vec![(
        tag,
        UnaccountedAddressResolution::AddressId(String::from("ip-second")),
    )];
    let second_step = replay_with(&store, &second_cleanup, &path, &second).await;

    match &second_step {
        ReplayStep::Settled => {}
        ReplayStep::Kept(reason) => {
            panic!(
                "the completing pass kept the journal: {}",
                render_kept_reason(reason)
            )
        }
        ReplayStep::Skipped => panic!("the completing pass skipped the journal"),
        ReplayStep::Interrupted(signal) => {
            panic!("the completing pass was interrupted: {signal:?}")
        }
    }
    assert!(!path.exists(), "the settled journal must be removed");
    assert_eq!(
        observed(&second_cleanup),
        Observed {
            unaccounted: false,
            unknown: false,
            orphan: Some(Disposition::Owned),
            orphan_dynamic: Some(true),
            second: Some(Disposition::Owned),
            second_dynamic: Some(true),
            remaining: Vec::new(),
        }
    );
}

#[tokio::test]
async fn an_unknown_address_keeps_the_journal_without_running_cleanup() {
    let temp = TempDir::new().expect("a temporary directory must be created");
    let store = journal_store(&temp);
    let (tag, path) = write_two_address_journal(&store);
    let cleanup = CapturingCleanup::new();
    let resolutions = vec![(
        tag,
        UnaccountedAddressResolution::AddressId(String::from("ip-unlisted")),
    )];

    let step = replay_with(&store, &cleanup, &path, &resolutions).await;

    match &step {
        ReplayStep::Kept(reason) => {
            let rendered = render_kept_reason(reason);
            assert!(
                rendered.contains("could not be recorded") && rendered.contains("ip-unlisted"),
                "the refusal must name the unlisted address: {rendered}"
            );
        }
        ReplayStep::Settled | ReplayStep::Skipped | ReplayStep::Interrupted(_) => {
            panic!("an unlisted address must keep the journal before cleanup")
        }
    }
    assert!(
        path.exists(),
        "the journal must remain after a refused resolution"
    );
    assert!(
        cleanup
            .observed
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .is_none(),
        "cleanup must not run when a resolution is refused"
    );
}

#[tokio::test]
async fn confirmed_removal_clears_every_unaccounted_address() {
    let temp = TempDir::new().expect("a temporary directory must be created");
    let store = journal_store(&temp);
    let (tag, path) = write_two_address_journal(&store);
    let cleanup = CapturingCleanup::new();
    let resolutions = vec![(tag, UnaccountedAddressResolution::Removed)];

    let step = replay_with(&store, &cleanup, &path, &resolutions).await;

    assert!(
        matches!(step, ReplayStep::Settled),
        "a confirmed removal must settle the journal"
    );
    assert!(!path.exists(), "the settled journal must be removed");
    assert_eq!(
        observed(&cleanup),
        Observed {
            unaccounted: false,
            unknown: false,
            orphan: Some(Disposition::Borrowed),
            orphan_dynamic: Some(false),
            second: Some(Disposition::Borrowed),
            second_dynamic: Some(false),
            remaining: Vec::new(),
        }
    );
}

#[test]
fn several_address_ids_for_one_tag_are_accepted_but_removal_conflicts() {
    use super::super::address_resolution::validate_unique;

    let tag = AllocationTag::parse("mriya-alloc-one").expect("the fixture tag parses");
    let two_ids = vec![
        (
            tag.clone(),
            UnaccountedAddressResolution::AddressId(String::from("ip-orphan")),
        ),
        (
            tag.clone(),
            UnaccountedAddressResolution::AddressId(String::from("ip-second")),
        ),
    ];
    assert!(
        validate_unique(&two_ids).is_ok(),
        "one identifier per unaccounted address is valid"
    );

    let removal_and_id = vec![
        (tag.clone(), UnaccountedAddressResolution::Removed),
        (
            tag.clone(),
            UnaccountedAddressResolution::AddressId(String::from("ip-orphan")),
        ),
    ];
    assert!(
        validate_unique(&removal_and_id).is_err(),
        "a removal resolution cannot be combined with an identifier"
    );

    let two_removals = vec![
        (tag.clone(), UnaccountedAddressResolution::Removed),
        (tag, UnaccountedAddressResolution::Removed),
    ];
    assert!(
        validate_unique(&two_removals).is_err(),
        "a removal resolution cannot be repeated"
    );
}
