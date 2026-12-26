//! Failure paths of journal persistence, listing and removal.

use std::sync::Arc;

use rstest::rstest;

use super::{JournalDir, ensure_root, journal_dir, scope, write_file};
use crate::{
    ownership::{AllocationScope, AllocationTag, LedgerSink},
    recovery::{JournalError, JournalStore},
};

#[rstest]
fn a_listing_over_a_file_is_reported(journal_dir: JournalDir) {
    ensure_root(&journal_dir);
    let file = journal_dir.store.root().join("not-a-dir");
    write_file(&file, "{}");
    let store = JournalStore::at_root(file);

    let error = store.journals().expect_err("a file is not a directory");
    assert!(matches!(error, JournalError::Io { .. }), "{error:?}");
}

#[rstest]
fn a_write_under_a_file_parent_is_reported(journal_dir: JournalDir) {
    ensure_root(&journal_dir);
    let parent = journal_dir.store.root().join("blocking");
    write_file(&parent, "{}");
    let path = parent.join("journal.json");
    let journal = super::super::RecoveryJournal::with_path_for_test(path);

    let error = journal
        .write_contents_for_test("{}")
        .expect_err("a file cannot contain a journal");
    assert!(matches!(error, JournalError::Io { .. }), "{error:?}");
}

#[rstest]
fn removing_a_journal_from_a_missing_directory_succeeds(journal_dir: JournalDir) {
    ensure_root(&journal_dir);
    journal_dir
        .store
        .remove(&journal_dir.store.root().join("never.json"))
        .expect("an absent journal is already removed");
}

#[rstest]
fn an_unwritable_journal_reports_a_persist_failure(
    journal_dir: JournalDir,
    scope: AllocationScope,
) {
    ensure_root(&journal_dir);
    let blocking = journal_dir.store.root().join("file");
    write_file(&blocking, "{}");
    let tag = AllocationTag::generate();
    let sink: Arc<dyn LedgerSink> = Arc::new(super::super::RecoveryJournal::with_path_for_test(
        blocking.join("journal.json"),
    ));
    let ledger = crate::ownership::ResourceLedger::with_tag(scope, tag, Some(sink));

    let error = ledger
        .persist_initial()
        .expect_err("a journal under a file parent cannot be written");
    assert_ne!(error.message, "");
}

#[rstest]
fn malformed_json_is_reported_as_a_parse_failure(journal_dir: JournalDir) {
    ensure_root(&journal_dir);
    let path = journal_dir.store.root().join("broken.json");
    write_file(&path, "not json");

    let error = journal_dir
        .store
        .load(&path)
        .expect_err("malformed JSON must fail");
    assert!(matches!(error, JournalError::Parse { .. }), "{error:?}");
}

#[rstest]
fn a_journal_path_without_a_file_name_is_reported(journal_dir: JournalDir) {
    ensure_root(&journal_dir);
    let error = journal_dir
        .store
        .load(journal_dir.store.root())
        .expect_err("a directory is not a journal");
    assert!(matches!(error, JournalError::Io { .. }), "{error:?}");
}
