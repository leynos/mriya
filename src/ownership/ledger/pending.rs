//! In-flight create and init-format markers for the ownership ledger.
//!
//! These transitions must be durable before the provider call or format they
//! guard, so they live beside the ledger rather than in the recovery journal.
//! A transition whose write fails is rolled back in memory: the guarded action
//! never starts, so leaving the marker set would make a later recovery treat an
//! allocation or format as started when it was not.

use super::ResourceLedger;
use crate::ownership::{LedgerPersistError, PendingCreate};

impl ResourceLedger {
    /// Records that `pending` is about to be sent to the provider.
    ///
    /// # Errors
    ///
    /// Returns [`LedgerPersistError`] when the journal cannot record the
    /// in-flight request; the caller must not send it. The previous in-memory
    /// marker is restored, so it still describes the last durable transition.
    pub fn mark_pending_create(&self, pending: PendingCreate) -> Result<(), LedgerPersistError> {
        let mut state = self.lock();
        let previous = state.pending_create;
        state.pending_create = Some(pending);
        let snapshot = state.snapshot();
        match self.persist(&snapshot) {
            Ok(()) => Ok(()),
            Err(error) => {
                state.pending_create = previous;
                Err(error)
            }
        }
    }

    /// Clears the in-flight create after its outcome was recorded.
    ///
    /// # Errors
    ///
    /// Returns [`LedgerPersistError`] when the updated journal cannot be
    /// written; the previous in-memory marker is restored, so it still
    /// describes the last durable transition.
    pub fn clear_pending_create(&self) -> Result<(), LedgerPersistError> {
        let mut state = self.lock();
        let previous = state.pending_create;
        state.pending_create = None;
        let snapshot = state.snapshot();
        match self.persist(&snapshot) {
            Ok(()) => Ok(()),
            Err(error) => {
                state.pending_create = previous;
                Err(error)
            }
        }
    }

    /// Returns the create request that may still be in flight.
    #[must_use]
    pub fn pending_create(&self) -> Option<PendingCreate> { self.lock().pending_create }

    /// Records that formatting the init volume may start.
    ///
    /// # Errors
    ///
    /// Returns [`LedgerPersistError`] when the journal cannot record the
    /// transition; the caller must not format the volume. The previous
    /// in-memory marker is restored, so it still describes the last durable
    /// transition.
    pub fn mark_format_pending(&self) -> Result<(), LedgerPersistError> {
        let mut state = self.lock();
        let previous = state.format_pending;
        state.format_pending = true;
        let snapshot = state.snapshot();
        match self.persist(&snapshot) {
            Ok(()) => Ok(()),
            Err(error) => {
                state.format_pending = previous;
                Err(error)
            }
        }
    }

    /// Clears the formatting marker after a formatting failure.
    ///
    /// # Errors
    ///
    /// Returns [`LedgerPersistError`] when the updated journal cannot be
    /// written; the previous in-memory marker is restored, so it still
    /// describes the last durable transition.
    pub fn clear_format_pending(&self) -> Result<(), LedgerPersistError> {
        let mut state = self.lock();
        let previous = state.format_pending;
        state.format_pending = false;
        let snapshot = state.snapshot();
        match self.persist(&snapshot) {
            Ok(()) => Ok(()),
            Err(error) => {
                state.format_pending = previous;
                Err(error)
            }
        }
    }

    /// Reports whether the init volume may have been formatted.
    #[must_use]
    pub fn has_format_pending(&self) -> bool { self.lock().format_pending }
}
