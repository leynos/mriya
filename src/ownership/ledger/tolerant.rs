//! Tolerant ledger mutations for deliberately best-effort callers.
//!
//! The durable mutators on [`ResourceLedger`] return a
//! [`LedgerPersistError`] to their caller. A caller that has decided to
//! continue despite a failed write — recovery or cleanup work that keeps the
//! journal for a later attempt, or an error path that is already reporting a
//! primary failure — uses the matching `_tolerant` method instead. That method
//! records the same failure in [`ResourceLedger::warnings`], so the choice is
//! visible at the call site rather than hidden inside the mutator.
//!
//! Tolerance never changes what the ledger remembers: every method here
//! updates the in-memory state first, exactly as its durable counterpart does,
//! and only the delivery of the failure differs.

use super::ResourceLedger;
use crate::ownership::{Disposition, LedgerEntry, LedgerPersistError, LedgerSnapshot, ResourceRef};

impl ResourceLedger {
    /// Records `resource` and collects a persistence failure as a warning.
    ///
    /// Use this only where continuing with a warning is safe: the in-memory
    /// record still drives cleanup in this process, and the eventual report
    /// names the failed journal write. Every other caller should use
    /// [`ResourceLedger::record`] and handle its error.
    ///
    /// # Parameters
    ///
    /// - `resource`: the allocation to record.
    /// - `disposition`: what cleanup may do with it.
    pub fn record_tolerant(&self, resource: ResourceRef, disposition: Disposition) {
        if let Err(error) = self.record(resource, disposition) {
            self.collect_warning(error);
        }
    }

    /// Replaces the recorded entries and collects a persistence failure as a
    /// warning.
    ///
    /// Use this only for a deliberate best-effort update; every other caller
    /// should use [`ResourceLedger::replace_entries`] and handle its error.
    ///
    /// # Parameters
    ///
    /// - `entries`: the complete recorded set.
    pub fn replace_entries_tolerant(&self, entries: Vec<LedgerEntry>) {
        if let Err(error) = self.replace_entries(entries) {
            self.collect_warning(error);
        }
    }

    /// Restores a recovered snapshot and collects a persistence failure as a
    /// warning.
    ///
    /// Use this only for a deliberate best-effort restore; every other caller
    /// should use [`ResourceLedger::restore_snapshot`] and handle its error.
    ///
    /// # Parameters
    ///
    /// - `restored`: the snapshot to restore.
    pub fn restore_snapshot_tolerant(&self, restored: LedgerSnapshot) {
        if let Err(error) = self.restore_snapshot(restored) {
            self.collect_warning(error);
        }
    }

    /// Marks the allocation outcome unknown and collects a persistence failure
    /// as a warning.
    ///
    /// This is the appropriate choice on an error or cancellation path that
    /// already reports a primary failure, and where the in-flight create
    /// marker still tells recovery to reconcile the tag. Every other caller
    /// should use [`ResourceLedger::mark_outcome_unknown`] and handle its
    /// error.
    pub fn mark_outcome_unknown_tolerant(&self) {
        if let Err(error) = self.mark_outcome_unknown() {
            self.collect_warning(error);
        }
    }

    /// Appends `error` to the collected warnings.
    fn collect_warning(&self, error: LedgerPersistError) {
        self.lock().warnings.push(error.message);
    }
}
