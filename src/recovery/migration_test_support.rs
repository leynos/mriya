//! Deterministic removal-failure injection for obsolete-artefact tests.
//!
//! Removal after retirement is best-effort, so a real deletion failure is
//! harmless but hard to provoke for a single file on a writable directory.
//! Tests register the logical journal and artefact kind to leave the retired
//! entry in place, matching a failed `remove_file`/`remove_dir_all`.

use std::sync::{Mutex, PoisonError};

use super::ArtefactKind;

/// Journal and artefact kind pairs whose post-retirement deletion is skipped.
static SKIPPED: Mutex<Vec<(String, ArtefactKind)>> = Mutex::new(Vec::new());

/// Reports whether deletion for this journal and artefact kind is skipped.
pub(in crate::recovery) fn should_skip_removal(journal_name: &str, kind: ArtefactKind) -> bool {
    SKIPPED
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .iter()
        .any(|(name, entry_kind)| name == journal_name && *entry_kind == kind)
}

/// Guard that unregisters one skipped deletion when dropped.
pub(in crate::recovery) struct SkipRemoval {
    /// Logical journal name whose removal is skipped.
    journal_name: String,
    /// Artefact kind whose removal is skipped.
    kind: ArtefactKind,
}

impl Drop for SkipRemoval {
    fn drop(&mut self) {
        let mut skipped = SKIPPED.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(position) = skipped
            .iter()
            .position(|(name, kind)| name == &self.journal_name && *kind == self.kind)
        {
            skipped.remove(position);
        }
    }
}

/// Skips post-retirement deletion for `journal_name` and `kind` until the
/// returned guard is dropped.
pub(in crate::recovery) fn skip_removal(journal_name: &str, kind: ArtefactKind) -> SkipRemoval {
    SKIPPED
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .push((journal_name.to_owned(), kind));
    SkipRemoval {
        journal_name: journal_name.to_owned(),
        kind,
    }
}
