//! Unit tests for ledger creation and configured-volume protection.
//!
//! The effective configuration the run selects is covered separately in
//! [`super::config_tests`], because it needs a hermetic layering fixture that
//! would otherwise dominate this module.

use camino::{Utf8Path, Utf8PathBuf};
use mriya::{
    AllocationScope,
    AllocationTag,
    JournalStore,
    LedgerSink,
    ownership::LedgerSnapshot,
    recovery::STATE_DIR_ENV,
};
use rstest::{fixture, rstest};
use tempfile::TempDir;

use super::{
    open_ledger,
    open_ledger_with,
    recovery::{ReplayPermission, ownerless_journal_diagnostic, replay_permission},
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

    warn_about_pending_journals(&env, &mut output).expect("a resolved, empty store must not fail");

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

    warn_about_pending_journals(&env, &mut output).expect("a resolved store must not fail");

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

#[cfg(test)]
mod retention;

/// A store that cannot resolve its state directory is an error, not silence.
#[test]
fn an_unresolvable_state_directory_is_reported() {
    let mut env = mockable::MockEnv::new();
    env.expect_raw()
        .returning(|_| Err(std::env::VarError::NotPresent));
    env.expect_string().returning(|_| None);
    let mut output = Vec::new();

    let error = warn_about_pending_journals(&env, &mut output)
        .expect_err("no state directory must not report a clean check");

    assert!(
        matches!(error, mriya::JournalError::NoStateDir),
        "the missing state directory must be named: {error:?}"
    );
    assert!(output.is_empty(), "a failed check writes no warning");
}

/// A journal directory that cannot be listed is an error, not an empty list.
#[test]
fn an_unlistable_journal_directory_is_reported() -> Result<(), String> {
    // A regular file where the journals directory should be makes the listing
    // fail; the error must surface instead of reading as "no journals".
    let (_temp, base, env) = state_environment();
    let runs = base.join("mriya").join("runs");
    let parent = runs.parent().expect("the runs dir has a parent");
    cap_std::fs_utf8::Dir::create_ambient_dir_all(parent, cap_std::ambient_authority())
        .map_err(|error| format!("the mriya directory must be created: {error}"))?;
    let root = cap_std::fs_utf8::Dir::open_ambient_dir(parent, cap_std::ambient_authority())
        .map_err(|error| format!("the mriya directory must open: {error}"))?;
    root.write("runs", "not a directory")
        .map_err(|error| format!("the blocking file must be written: {error}"))?;
    let mut output = Vec::new();

    let Err(error) = warn_about_pending_journals(&env, &mut output) else {
        return Err(String::from(
            "an unlistable journal directory must be reported",
        ));
    };

    if !matches!(error, mriya::JournalError::Io { .. }) {
        return Err(format!(
            "the listing failure must be an I/O error: {error:?}"
        ));
    }
    if !output.is_empty() {
        return Err(String::from("a failed check writes no warning"));
    }
    Ok(())
}
