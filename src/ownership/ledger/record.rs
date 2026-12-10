//! Durable recording transitions for the ownership ledger.
//!
//! These methods report a persistence failure to a caller whose next step is
//! unsafe unless the allocation is durably recorded, unlike the tolerant
//! [`ResourceLedger::record`], which collects the same condition as a warning.

use super::ResourceLedger;
use crate::ownership::{Disposition, LedgerError, ResourceKind, ResourceRef};

impl ResourceLedger {
    /// Records `resource` and reports whether the change reached the journal.
    ///
    /// Unlike [`ResourceLedger::record`], a persistence failure is returned
    /// rather than collected, for a caller whose next step is unsafe unless
    /// the allocation is durably recorded.
    ///
    /// # Parameters
    ///
    /// - `resource`: the allocation to record.
    /// - `disposition`: what cleanup may do with it.
    ///
    /// # Returns
    ///
    /// `Ok(())` once memory and the journal agree.
    ///
    /// # Errors
    ///
    /// Returns [`LedgerError::Persist`] when the journal write fails; the
    /// in-memory record is still updated so this process can clean it up.
    pub fn record_durable(
        &self,
        resource: ResourceRef,
        disposition: Disposition,
    ) -> Result<(), LedgerError> {
        let mut state = self.lock();
        state.upsert(resource, disposition);
        let snapshot = state.snapshot();
        self.persist(&snapshot).map_err(|err| LedgerError::Persist {
            message: err.message,
        })
    }

    /// Records every entry of `entries` and persists them in one snapshot.
    ///
    /// Unlike calling [`ResourceLedger::record_durable`] once per entry, this
    /// updates memory for the whole set before the single journal write. A
    /// failure therefore leaves every entry in memory for this process to clean
    /// up, while the journal may still show the earlier state.
    ///
    /// # Parameters
    ///
    /// - `entries`: the resources to upsert, each with its disposition.
    ///
    /// # Returns
    ///
    /// `Ok(())` once memory and the journal agree.
    ///
    /// # Errors
    ///
    /// Returns [`LedgerError::Persist`] when the single journal write fails; all
    /// entries are still present in memory.
    ///
    /// # Examples
    ///
    /// ```ignore
    /// ledger
    ///     .record_all_durable(vec![
    ///         (ResourceRef::server("srv-1", "fr-par-1"), Disposition::Owned),
    ///         (ResourceRef::public_ip("ip-1", "fr-par-1", true), Disposition::Owned),
    ///     ])
    ///     .expect("the journal accepts the allocation");
    /// assert_eq!(ledger.entries().len(), 2);
    /// ```
    pub fn record_all_durable(
        &self,
        entries: Vec<(ResourceRef, Disposition)>,
    ) -> Result<(), LedgerError> {
        let mut state = self.lock();
        for (resource, disposition) in entries {
            state.upsert(resource, disposition);
        }
        let snapshot = state.snapshot();
        self.persist(&snapshot).map_err(|err| LedgerError::Persist {
            message: err.message,
        })
    }

    /// Changes the disposition recorded for an already-recorded resource.
    ///
    /// # Errors
    ///
    /// Returns [`LedgerError::NotRecorded`] when no entry names `kind` and
    /// `id`, and [`LedgerError::Persist`] when the change could not be written
    /// to the journal. The in-memory disposition is updated even then, so this
    /// process still honours it.
    pub fn promote(
        &self,
        kind: ResourceKind,
        id: &str,
        disposition: Disposition,
    ) -> Result<(), LedgerError> {
        let mut state = self.lock();
        let Some(entry) = state
            .entries
            .iter_mut()
            .find(|entry| entry.resource.matches(kind, id))
        else {
            return Err(LedgerError::NotRecorded {
                kind,
                id: id.to_owned(),
            });
        };
        entry.disposition = disposition;
        let snapshot = state.snapshot();
        self.persist(&snapshot).map_err(|err| LedgerError::Persist {
            message: err.message,
        })
    }
}
