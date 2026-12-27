//! Generated allocation tags checked against the journal path invariants.
//!
//! A journal path is always one file-name component directly under the store
//! root, never names the parent directory, and never carries a path separator.
//! Distinct tags never share a journal file, while a safe tag keeps its exact
//! name. The named cases in the sibling `journal` module pin the encoding
//! examples; these properties cover arbitrary tags.

use camino::Utf8PathBuf;
use proptest::prelude::*;

use super::JournalStore;
use crate::ownership::{ALLOCATION_TAG_PREFIX, AllocationTag};

/// Builds a store rooted at a path that is never opened by these pure checks.
fn store() -> JournalStore { JournalStore::at_root(Utf8PathBuf::from("/nonexistent/mriya/runs")) }

/// Parses an allocation tag built from an arbitrary suffix.
fn parsed_tag(suffix: &str) -> Option<AllocationTag> {
    AllocationTag::parse(&format!("{ALLOCATION_TAG_PREFIX}{suffix}"))
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(64))]

    /// Any accepted tag names one file-name component directly under the root.
    #[test]
    fn every_journal_path_stays_under_the_root(suffix in any::<String>()) {
        let Some(tag) = parsed_tag(&suffix) else {
            return Ok(());
        };
        let store = store();
        let path = store.journal_path(&tag);

        prop_assert_eq!(path.parent(), Some(store.root()));
        let name = path.file_name().expect("a journal path has a file name");
        prop_assert!(!name.contains('/'), "the name must not contain `/`: {name}");
        prop_assert!(!name.contains('\\'), "the name must not contain `\\`: {name}");
        prop_assert_ne!(name, "..", "the name must not name the parent directory");
        prop_assert!(
            name.strip_suffix(".json").is_some(),
            "the name must be a journal file: {name}"
        );
    }

    /// Distinct accepted tags never share a journal path.
    #[test]
    fn distinct_tags_never_share_a_journal_path(
        first in any::<String>(),
        second in any::<String>(),
    ) {
        let (Some(first_tag), Some(second_tag)) =
            (parsed_tag(&first), parsed_tag(&second))
        else {
            return Ok(());
        };
        let store = store();
        let first_path = store.journal_path(&first_tag);
        let second_path = store.journal_path(&second_tag);

        if first_tag == second_tag {
            prop_assert_eq!(first_path, second_path);
        } else {
            prop_assert_ne!(
                first_path,
                second_path,
                "distinct tags `{}` and `{}` must not collide",
                first_tag,
                second_tag
            );
        }
    }

    /// A safe tag keeps its exact name under the root.
    #[test]
    fn a_safe_tag_keeps_its_exact_name(suffix in any::<String>()) {
        let Some(tag) = parsed_tag(&suffix) else {
            return Ok(());
        };
        let store = store();
        let path = store.journal_path(&tag);

        if JournalStore::is_safe_journal_name(&tag) {
            prop_assert_eq!(path, store.root().join(format!("{tag}.json")));
        }
    }
}
