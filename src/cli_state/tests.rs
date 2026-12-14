//! Unit tests for ledger creation and configured-volume protection.
//!
//! The effective configuration the run selects is covered separately in
//! [`super::config_tests`], because it needs a hermetic layering fixture that
//! would otherwise dominate this module.

use camino::{Utf8Path, Utf8PathBuf};
use mriya::{
    AllocationScope,
    AllocationTag,
    Disposition,
    JournalStore,
    LedgerEntry,
    LedgerSink,
    ResourceKind,
    ResourceRef,
    ownership::LedgerSnapshot,
    recovery::STATE_DIR_ENV,
};
use rstest::{fixture, rstest};
use tempfile::TempDir;

use super::{
    open_ledger,
    open_ledger_with,
    preserve_formatted_volume,
    recovery::{ReplayPermission, ownerless_journal_diagnostic, replay_permission},
    retain_configured_volume,
    warn_about_pending_journals,
    warn_with,
};

/// Owns a temporary journal directory and the store rooted inside it.
#[fixture]
fn store() -> (TempDir, JournalStore) {
    let temp = TempDir::new().expect("a temporary directory must be created");
    let root = Utf8PathBuf::from_path_buf(temp.path().to_path_buf())
        .expect("the temporary path must be UTF-8")
        .join("mriya")
        .join("runs");
    (temp, JournalStore::at_root(root))
}

#[test]
fn the_refusal_names_the_journal_and_the_force_flag() {
    let path = camino::Utf8Path::new("/state/mriya/runs/a.json");

    let diagnostic = ownerless_journal_diagnostic(path);

    assert!(diagnostic.contains(path.as_str()), "{diagnostic}");
    assert!(diagnostic.contains("mriya recover --force"), "{diagnostic}");
}

#[test]
fn a_live_owner_is_skipped_even_with_force() {
    let Some(owner) = mriya::recovery::ProcessIdentity::current() else {
        // A host without /proc cannot identify any owner; the ownerless cases
        // in the permission module cover the policy that applies there.
        return;
    };
    assert_eq!(replay_permission(Some(owner), true), ReplayPermission::Live);
}

/// Creates a temporary state base, the journal root beneath it, and the
/// environment that selects that base.
fn state_environment() -> (TempDir, Utf8PathBuf, mockable::MockEnv) {
    let temp = TempDir::new().expect("a temporary directory must be created");
    let base = Utf8PathBuf::from_path_buf(temp.path().to_path_buf())
        .expect("the temporary path must be UTF-8");
    let for_raw = base.to_string();
    let for_string = for_raw.clone();
    let mut env = mockable::MockEnv::new();
    env.expect_raw().returning(move |key| {
        if key == STATE_DIR_ENV {
            Ok(for_raw.clone())
        } else {
            Err(std::env::VarError::NotPresent)
        }
    });
    env.expect_string().returning(move |key| {
        if key == STATE_DIR_ENV {
            Some(for_string.clone())
        } else {
            None
        }
    });
    (temp, base, env)
}

/// Writes one empty journal beneath `base` through the production sink, so the
/// warning path sees a real journal file.
fn write_journal(base: &Utf8Path) -> mriya::RecoveryJournal {
    let tag = AllocationTag::generate();
    let journal = JournalStore::at_root(base.join("mriya").join("runs")).handle(&tag);
    let snapshot = LedgerSnapshot {
        allocation: tag,
        scope: AllocationScope::new("fr-par-1", "project"),
        entries: Vec::new(),
        outcome_unknown: false,
        pending_create: None,
        format_pending: false,
        format_pending_volume: None,
    };
    journal
        .persist(&snapshot)
        .expect("the journal fixture must persist");
    journal
}

#[test]
fn the_warning_path_creates_no_journal() {
    let (_temp, base, env) = state_environment();
    let mut output = Vec::new();

    warn_about_pending_journals(&env, &mut output);

    assert!(output.is_empty(), "no journal means no warning");
    assert!(
        !base.join("mriya").join("runs").exists(),
        "the warning must not create a journal directory"
    );
}

#[test]
fn the_warning_reports_a_journal_in_the_injected_state_directory() {
    let (_temp, base, env) = state_environment();
    let journal = write_journal(&base);
    let runs = base.join("mriya").join("runs");
    let mut output = Vec::new();

    warn_about_pending_journals(&env, &mut output);

    let rendered = String::from_utf8(output).expect("the warning must be UTF-8");
    assert!(rendered.contains("1 recovery journal(s)"), "{rendered}");
    assert!(rendered.contains("mriya recover"), "{rendered}");
    assert!(rendered.contains(runs.as_str()), "{rendered}");
    assert!(
        journal.path().exists(),
        "the warning must not remove the journal"
    );
}

#[test]
fn open_ledger_uses_the_injected_state_directory() {
    let (_temp, base, env) = state_environment();
    let runs = base.join("mriya").join("runs");

    let ledger = open_ledger(AllocationScope::new("fr-par-1", "project"), &env)
        .expect("the injected state directory must resolve");

    let path = ledger.journal_path().expect("a journal path must exist");
    assert_eq!(path.parent(), Some(runs.as_path()), "{path}");
}

#[rstest]
fn open_ledger_uses_a_journal_sink(store: (TempDir, JournalStore)) {
    let (_temp, journal_store) = store;
    let ledger = open_ledger_with(&journal_store, AllocationScope::new("fr-par-1", "project"));

    let path = ledger.journal_path().expect("a journal path must exist");
    assert!(
        path.extension()
            .is_some_and(|extension| extension.eq_ignore_ascii_case("json")),
        "{path}"
    );
    assert_eq!(ledger.scope().zone, "fr-par-1");
}

#[test]
fn no_warning_is_written_without_journals() {
    let (_temp, store) = store();
    let mut output = Vec::new();

    warn_with(&store, &[], &mut output);

    assert_eq!(output.len(), 0);
}

#[test]
fn the_warning_names_the_journal_count_and_directory() {
    let (_temp, store) = store();
    let mut output = Vec::new();
    let paths = vec![store.root().join("a.json"), store.root().join("b.json")];

    warn_with(&store, &paths, &mut output);

    let rendered = String::from_utf8(output).expect("the warning must be UTF-8");
    assert!(rendered.contains("2 recovery journal(s)"), "{rendered}");
    assert!(rendered.contains("mriya recover"), "{rendered}");
    assert!(rendered.contains(store.root().as_str()), "{rendered}");
}

/// Builds an in-memory ledger in the standard test scope.
fn ledger() -> mriya::ResourceLedger {
    mriya::ResourceLedger::in_memory(AllocationScope::new("fr-par-1", "project"))
}

#[test]
fn recovery_preserves_the_marked_cache_even_when_the_root_is_recorded_first() {
    let ledger = ledger();
    // Nothing about the entry order identifies the cache: the helper's local
    // root was recorded first here, so only the marker's identifier can select
    // the right volume.
    ledger
        .record(
            ResourceRef::instance_volume("vol-root", "fr-par-1"),
            Disposition::Owned,
        )
        .expect("the in-memory ledger records the root");
    ledger
        .record(
            ResourceRef::instance_volume("vol-cache", "fr-par-1"),
            Disposition::Owned,
        )
        .expect("the in-memory ledger records the cache");
    ledger
        .mark_format_pending("vol-cache")
        .expect("the in-memory journal accepts the marker");

    preserve_formatted_volume(&ledger);

    assert_eq!(
        ledger
            .find(ResourceKind::InstanceVolume, "vol-cache")
            .map(|entry| entry.disposition),
        Some(Disposition::Retained),
        "the marked cache must be preserved regardless of entry order"
    );
    assert_eq!(
        ledger
            .find(ResourceKind::InstanceVolume, "vol-root")
            .map(|entry| entry.disposition),
        Some(Disposition::Owned),
        "the helper's local root must stay owned so cleanup deletes it"
    );
}

#[test]
fn a_legacy_format_marker_falls_back_to_the_first_recorded_volume() {
    let ledger = ledger();
    let cache = LedgerEntry::new(
        ResourceRef::instance_volume("vol-cache", "fr-par-1"),
        Disposition::Owned,
    );
    let root = LedgerEntry::new(
        ResourceRef::instance_volume("vol-root", "fr-par-1"),
        Disposition::Owned,
    );
    // A journal written before the marker carried an identifier recorded the
    // cache first, then the helper root; that order is its compatibility
    // contract.
    ledger
        .restore_snapshot(LedgerSnapshot {
            allocation: ledger.tag(),
            scope: ledger.scope(),
            entries: vec![cache, root],
            outcome_unknown: false,
            pending_create: None,
            format_pending: true,
            format_pending_volume: None,
        })
        .expect("the in-memory ledger accepts the legacy snapshot");

    preserve_formatted_volume(&ledger);

    assert_eq!(
        ledger
            .find(ResourceKind::InstanceVolume, "vol-cache")
            .map(|entry| entry.disposition),
        Some(Disposition::Retained),
        "a legacy marker preserves the first recorded volume"
    );
    assert_eq!(
        ledger
            .find(ResourceKind::InstanceVolume, "vol-root")
            .map(|entry| entry.disposition),
        Some(Disposition::Owned),
        "the fallback must still leave the helper root owned"
    );
}

#[test]
fn a_marked_volume_that_is_not_recorded_preserves_nothing() {
    let ledger = ledger();
    ledger
        .record(
            ResourceRef::instance_volume("vol-root", "fr-par-1"),
            Disposition::Owned,
        )
        .expect("the in-memory ledger records the root");
    ledger
        .mark_format_pending("vol-missing")
        .expect("the in-memory journal accepts the marker");

    preserve_formatted_volume(&ledger);

    assert_eq!(
        ledger
            .find(ResourceKind::InstanceVolume, "vol-root")
            .map(|entry| entry.disposition),
        Some(Disposition::Owned),
        "a named marker must never fall back to the helper root"
    );
}

#[test]
fn a_configured_formatted_cache_does_not_preserve_the_root() {
    let ledger = ledger();
    ledger
        .record(
            ResourceRef::instance_volume("vol-cache", "fr-par-1"),
            Disposition::Owned,
        )
        .expect("the in-memory ledger records the cache");
    ledger
        .record(
            ResourceRef::instance_volume("vol-root", "fr-par-1"),
            Disposition::Owned,
        )
        .expect("the in-memory ledger records the root");
    ledger
        .mark_format_pending("vol-cache")
        .expect("the in-memory journal accepts the marker");

    // The configured-ID policy promotes the cache first; the format policy
    // must still recognize it as the cache and leave the root alone.
    retain_configured_volume(&ledger, Some("vol-cache"));
    preserve_formatted_volume(&ledger);

    assert_eq!(
        ledger
            .find(ResourceKind::InstanceVolume, "vol-cache")
            .map(|entry| entry.disposition),
        Some(Disposition::Retained)
    );
    assert_eq!(
        ledger
            .find(ResourceKind::InstanceVolume, "vol-root")
            .map(|entry| entry.disposition),
        Some(Disposition::Owned),
        "the configured cache must not cause the root to be preserved"
    );
}

#[test]
fn a_format_marker_without_an_instance_volume_changes_nothing() {
    let ledger = ledger();
    ledger
        .record(ResourceRef::server("srv-1", "fr-par-1"), Disposition::Owned)
        .expect("the in-memory ledger records the server");
    ledger
        .mark_format_pending("vol-cache")
        .expect("the in-memory journal accepts the marker");

    preserve_formatted_volume(&ledger);

    assert_eq!(
        ledger
            .find(ResourceKind::Server, "srv-1")
            .map(|entry| entry.disposition),
        Some(Disposition::Owned)
    );
    assert_eq!(
        ledger.entries_with(Disposition::Retained),
        Vec::new(),
        "a format marker without an instance volume must retain nothing"
    );
}

#[rstest]
#[case::matching(Some("vol-1"), Disposition::Retained)]
#[case::other(Some("vol-2"), Disposition::Owned)]
#[case::unset(None, Disposition::Owned)]
fn recovery_retains_only_the_configured_owned_volume(
    #[case] configured: Option<&str>,
    #[case] expected: Disposition,
) {
    let ledger = ledger();
    ledger
        .record(
            ResourceRef::instance_volume("vol-1", "fr-par-1"),
            Disposition::Owned,
        )
        .expect("the in-memory ledger persists");

    retain_configured_volume(&ledger, configured);

    assert_eq!(
        ledger
            .find(ResourceKind::InstanceVolume, "vol-1")
            .map(|entry| entry.disposition),
        Some(expected)
    );
}
