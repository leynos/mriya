//! Read-only views of the ownership ledger.
//!
//! These accessors answer questions about the in-memory record and its
//! collected warnings. They live apart from the mutators so the module that
//! defines the state transitions stays within its size limit.

use super::ResourceLedger;
use crate::ownership::{Disposition, JournalRef, LedgerEntry, ResourceKind};

impl ResourceLedger {
    /// Returns the opaque journal reference backing this ledger, when it has
    /// one.
    ///
    /// The reference is domain text rather than a path. The journal adapter
    /// owns the mapping from a reference to a file, so a caller that reports
    /// the journal never depends on a file-system type.
    #[must_use]
    pub fn journal_path(&self) -> Option<JournalRef> {
        self.sink.as_ref().and_then(|sink| sink.location())
    }

    /// Returns a copy of every recorded entry.
    #[must_use]
    pub fn entries(&self) -> Vec<LedgerEntry> { self.lock().entries.clone() }

    /// Returns the entry for `kind` and `id`, when one exists.
    #[must_use]
    pub fn find(&self, kind: ResourceKind, id: &str) -> Option<LedgerEntry> {
        self.lock()
            .entries
            .iter()
            .find(|entry| entry.resource.matches(kind, id))
            .cloned()
    }

    /// Returns every entry of `kind`.
    #[must_use]
    pub fn entries_of(&self, kind: ResourceKind) -> Vec<LedgerEntry> {
        self.lock()
            .entries
            .iter()
            .filter(|entry| entry.resource.kind() == kind)
            .cloned()
            .collect()
    }

    /// Returns every entry with `disposition`.
    #[must_use]
    pub fn entries_with(&self, disposition: Disposition) -> Vec<LedgerEntry> {
        self.lock()
            .entries
            .iter()
            .filter(|entry| entry.disposition == disposition)
            .cloned()
            .collect()
    }

    /// Returns the non-fatal persistence failures collected so far.
    ///
    /// Only the deliberately tolerant mutators (`record_tolerant`,
    /// `replace_entries_tolerant`, `restore_snapshot_tolerant`, and
    /// `mark_outcome_unknown_tolerant`) collect warnings; the durable mutators
    /// return [`crate::ownership::LedgerPersistError`] instead. Either way the
    /// in-memory record is already updated, so cleanup in this process still
    /// sees the resource. [`ResourceLedger::promote`] reports the same
    /// condition as an error instead, because a caller that must not continue
    /// relies on it.
    #[must_use]
    pub fn warnings(&self) -> Vec<String> { self.lock().warnings.clone() }
}
