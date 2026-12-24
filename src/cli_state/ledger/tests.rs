//! Unit tests for ledger creation and the pending-journal warning.
//!
//! Every case drives the store-based seam, so the state directory is an
//! injected environment or a temporary store rather than the developer's own.

use camino::Utf8Path;
use mriya::{AllocationScope, AllocationTag, JournalStore, LedgerSink, ownership::LedgerSnapshot};
use rstest::{fixture, rstest};
use tempfile::TempDir;

use super::{
    open_ledger,
    open_ledger_with,
    warn_about_pending_journals,
    warn_about_pending_journals_with,
    warn_with,
};

/// Owns a temporary journal directory and the store rooted inside it.
#[fixture]
fn store() -> (TempDir, JournalStore) {
    let temp = TempDir::new().expect("a temporary directory must be created");
    let root = camino::Utf8PathBuf::from_path_buf(temp.path().to_path_buf())
        .expect("the temporary path must be UTF-8")
        .join("mriya")
        .join("runs");
    (temp, JournalStore::at_root(root))
}

/// Creates a temporary state base and the environment that selects it.
fn state_environment() -> (TempDir, camino::Utf8PathBuf, mockable::MockEnv) {
    let temp = TempDir::new().expect("a temporary directory must be created");
    let base = camino::Utf8PathBuf::from_path_buf(temp.path().to_path_buf())
        .expect("the temporary path must be UTF-8");
    let for_raw = base.to_string();
    let for_string = for_raw.clone();
    let mut env = mockable::MockEnv::new();
    env.expect_raw().returning(move |key| {
        if key == mriya::recovery::STATE_DIR_ENV {
            Ok(for_raw.clone())
        } else {
            Err(std::env::VarError::NotPresent)
        }
    });
    env.expect_string().returning(move |key| {
        if key == mriya::recovery::STATE_DIR_ENV {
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
    let journal = JournalStore::at_root(base.join("mriya").join("runs"))
        .handle(&tag, &mriya::recovery::AmbientIdentity)
        .expect("the identity is readable");
    let snapshot = LedgerSnapshot {
        allocation: tag,
        scope: AllocationScope::new("fr-par-1", "project"),
        entries: Vec::new(),
        outcome_unknown: false,
        pending_create: None,
        format_pending: false,
        format_pending_volume: None,
        reported_root_id: None,
        attachment_uncertain: None,
        root_unproven: false,
        public_addresses_unaccounted: false,
        unaccounted_public_addresses: Vec::new(),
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

/// A store passed directly is inspected without resolving an environment, and
/// the warning names its journals without removing them.
///
/// This is the seam a caller without an environment uses: it proves the check
/// reads the store it was given rather than the process environment.
#[rstest]
fn the_store_warning_reads_the_injected_store(store: (TempDir, JournalStore)) {
    let (_temp, journal_store) = store;
    let journal = write_journal_in(&journal_store);
    let mut output = Vec::new();

    warn_about_pending_journals_with(&journal_store, &mut output)
        .expect("a resolved store must not fail");

    let rendered = String::from_utf8(output).expect("the warning must be UTF-8");
    assert!(rendered.contains("1 recovery journal(s)"), "{rendered}");
    assert!(
        journal.path().exists(),
        "the warning must not remove the journal"
    );
}

/// Writes one empty journal directly into `store` and returns its handle.
fn write_journal_in(store: &JournalStore) -> mriya::RecoveryJournal {
    let tag = AllocationTag::generate();
    let journal = store
        .handle(&tag, &mriya::recovery::AmbientIdentity)
        .expect("the identity is readable");
    let snapshot = LedgerSnapshot {
        allocation: tag,
        scope: AllocationScope::new("fr-par-1", "project"),
        entries: Vec::new(),
        outcome_unknown: false,
        pending_create: None,
        format_pending: false,
        format_pending_volume: None,
        reported_root_id: None,
        attachment_uncertain: None,
        root_unproven: false,
        public_addresses_unaccounted: false,
        unaccounted_public_addresses: Vec::new(),
    };
    journal
        .persist(&snapshot)
        .expect("the journal fixture must persist");
    journal
}

/// An unreadable store reports the failure instead of a clean check.
#[test]
fn the_store_warning_reports_an_unlistable_directory() -> Result<(), String> {
    let temp = TempDir::new().map_err(|error| format!("tempdir: {error}"))?;
    let base = camino::Utf8Path::from_path(temp.path())
        .ok_or_else(|| String::from("the temporary path must be UTF-8"))?;
    let store = JournalStore::at_root(base.join("runs"));
    let dir = cap_std::fs_utf8::Dir::open_ambient_dir(base, cap_std::ambient_authority())
        .map_err(|error| format!("the temporary directory must open: {error}"))?;
    dir.write("runs", "not a directory")
        .map_err(|error| format!("the blocking file must be written: {error}"))?;
    let mut output = Vec::new();

    let Err(error) = warn_about_pending_journals_with(&store, &mut output) else {
        return Err(String::from("an unlistable store must report its failure"));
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

#[test]
fn open_ledger_uses_the_injected_state_directory() {
    let (_temp, base, env) = state_environment();
    let runs = base.join("mriya").join("runs");

    let ledger = open_ledger(AllocationScope::new("fr-par-1", "project"), &env)
        .expect("the injected state directory must resolve");

    let path = ledger
        .journal_path()
        .expect("a journal path must exist")
        .into_inner();
    assert!(
        path.as_str().starts_with(runs.as_str()),
        "the journal must live under the injected state directory: {path}"
    );
}

#[rstest]
fn open_ledger_uses_a_journal_sink(store: (TempDir, JournalStore)) {
    let (_temp, journal_store) = store;
    let ledger = open_ledger_with(
        &journal_store,
        AllocationScope::new("fr-par-1", "project"),
        &mriya::recovery::AmbientIdentity,
    )
    .expect("the identity is readable");

    let path = ledger
        .journal_path()
        .expect("a journal path must exist")
        .into_inner();
    assert!(
        path.as_str().to_ascii_lowercase().ends_with(".json"),
        "the journal must be a JSON file: {path}"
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
