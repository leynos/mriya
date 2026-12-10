//! Unit tests for ledger creation and recovery reporting.

use camino::Utf8PathBuf;
use mriya::{AllocationScope, CleanupReport, ResourceRef, recovery::ProcessIdentity};

use super::{
    recovery::{
        ReplayPermission,
        ownerless_journal_diagnostic,
        replay_permission,
        report_recovered,
    },
    *,
};

/// A process id that cannot be running, because no start time is readable for
/// it.
const fn dead_owner() -> ProcessIdentity {
    ProcessIdentity {
        pid: u32::MAX,
        start_time: 0,
    }
}

#[test]
fn an_ownerless_journal_is_refused_without_force() {
    assert_eq!(
        replay_permission(None, false),
        ReplayPermission::Unidentified
    );
}

#[test]
fn an_ownerless_journal_is_replayed_with_force() {
    assert_eq!(replay_permission(None, true), ReplayPermission::Allowed);
}

#[test]
fn the_refusal_names_the_journal_and_the_force_flag() {
    let path = camino::Utf8Path::new("/state/mriya/runs/a.json");

    let diagnostic = ownerless_journal_diagnostic(path);

    assert!(diagnostic.contains(path.as_str()), "{diagnostic}");
    assert!(diagnostic.contains("mriya recover --force"), "{diagnostic}");
}

#[test]
fn a_dead_owner_is_replayed_without_force() {
    assert_eq!(
        replay_permission(Some(dead_owner()), false),
        ReplayPermission::Allowed
    );
}

#[test]
fn a_live_owner_is_skipped_even_with_force() {
    let Some(owner) = ProcessIdentity::current() else {
        // A host without /proc cannot identify any owner; the policy that
        // applies there is covered by the ownerless cases.
        return;
    };
    assert_eq!(replay_permission(Some(owner), true), ReplayPermission::Live);
}

fn store() -> (tempfile::TempDir, JournalStore) {
    let temp = tempfile::TempDir::new().expect("a temporary directory must be created");
    let root = Utf8PathBuf::from_path_buf(temp.path().to_path_buf())
        .expect("the temporary path must be UTF-8")
        .join("mriya")
        .join("runs");
    (temp, JournalStore::at_root(root))
}

#[test]
fn open_ledger_uses_a_journal_sink() {
    let (_temp, store) = store();
    let ledger = open_ledger_with(&store, AllocationScope::new("fr-par-1", "project"));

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

#[test]
fn recovery_report_names_removed_and_preserved_resources() {
    let mut report = CleanupReport::default();
    report
        .removed
        .push(ResourceRef::server("srv-1", "fr-par-1"));
    report
        .preserved
        .push(ResourceRef::instance_volume("vol-1", "fr-par-1"));
    report.warnings.push(String::from("slow detach"));
    let tag = AllocationTag::parse("mriya-alloc-abc").expect("the tag must parse");
    let mut output = Vec::new();

    report_recovered(&mut output, &tag, &report, Some("vol-1"));

    let rendered = String::from_utf8(output).expect("the report must be UTF-8");
    assert!(rendered.contains("recovered mriya-alloc-abc"), "{rendered}");
    assert!(rendered.contains("removed"), "{rendered}");
    assert!(rendered.contains("retained"), "{rendered}");
    assert!(
        rendered.contains("SCW_DEFAULT_VOLUME_ID=vol-1"),
        "{rendered}"
    );
    assert!(rendered.contains("warning: slow detach"), "{rendered}");
    assert!(
        !rendered.contains("journal is kept"),
        "a configured volume keeps the journal removable: {rendered}"
    );
}

#[test]
fn an_unconfigured_retained_volume_keeps_the_journal() {
    let mut report = CleanupReport::default();
    report
        .preserved
        .push(ResourceRef::instance_volume("vol-1", "fr-par-1"));
    let tag = AllocationTag::parse("mriya-alloc-abc").expect("the tag must parse");
    let mut output = Vec::new();

    report_recovered(&mut output, &tag, &report, None);

    let rendered = String::from_utf8(output).expect("the report must be UTF-8");
    assert!(rendered.contains("journal is kept"), "{rendered}");
}

#[test]
fn recovery_preserves_a_volume_whose_formatting_started() {
    let ledger = ResourceLedger::in_memory(AllocationScope::new("fr-par-1", "project"));
    ledger.record(
        ResourceRef::instance_volume("vol-1", "fr-par-1"),
        Disposition::Owned,
    );
    ledger
        .mark_format_pending()
        .expect("the in-memory journal accepts the marker");

    preserve_formatted_volume(&ledger);

    assert_eq!(
        ledger
            .find(ResourceKind::InstanceVolume, "vol-1")
            .map(|entry| entry.disposition),
        Some(Disposition::Retained)
    );
}

#[test]
fn recovery_retains_only_the_configured_owned_volume() {
    let configured = ResourceLedger::in_memory(AllocationScope::new("fr-par-1", "project"));
    configured.record(
        ResourceRef::instance_volume("vol-1", "fr-par-1"),
        Disposition::Owned,
    );
    retain_configured_volume(&configured, Some("vol-1"));
    assert_eq!(
        configured
            .find(ResourceKind::InstanceVolume, "vol-1")
            .map(|entry| entry.disposition),
        Some(Disposition::Retained)
    );

    let other = ResourceLedger::in_memory(AllocationScope::new("fr-par-1", "project"));
    other.record(
        ResourceRef::instance_volume("vol-1", "fr-par-1"),
        Disposition::Owned,
    );
    retain_configured_volume(&other, Some("vol-2"));
    assert_eq!(
        other
            .find(ResourceKind::InstanceVolume, "vol-1")
            .map(|entry| entry.disposition),
        Some(Disposition::Owned)
    );
}
