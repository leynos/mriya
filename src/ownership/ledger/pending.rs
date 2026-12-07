//! In-flight create and init-format markers for the ownership ledger.
//!
//! These transitions must be durable before the provider call or format they
//! guard, so they live beside the ledger rather than in the recovery journal.

use super::ResourceLedger;
use crate::ownership::{LedgerPersistError, PendingCreate};

impl ResourceLedger {
    /// Records that `pending` is about to be sent to the provider.
    ///
    /// # Errors
    ///
    /// Returns [`LedgerPersistError`] when the journal cannot record the
    /// in-flight request; the caller must not send it.
    pub fn mark_pending_create(&self, pending: PendingCreate) -> Result<(), LedgerPersistError> {
        let mut state = self.lock();
        state.pending_create = Some(pending);
        self.persist(&state.snapshot())
    }

    /// Clears the in-flight create after its outcome was recorded.
    ///
    /// # Errors
    ///
    /// Returns [`LedgerPersistError`] when the updated journal cannot be
    /// written; the in-memory state is already clear.
    pub fn clear_pending_create(&self) -> Result<(), LedgerPersistError> {
        let mut state = self.lock();
        state.pending_create = None;
        self.persist(&state.snapshot())
    }

    /// Returns the create request that may still be in flight.
    #[must_use]
    pub fn pending_create(&self) -> Option<PendingCreate> { self.lock().pending_create }

    /// Records that formatting the init volume may start.
    ///
    /// # Errors
    ///
    /// Returns [`LedgerPersistError`] when the journal cannot record the
    /// transition; the caller must not format the volume.
    pub fn mark_format_pending(&self) -> Result<(), LedgerPersistError> {
        let mut state = self.lock();
        state.format_pending = true;
        self.persist(&state.snapshot())
    }

    /// Clears the formatting marker after a formatting failure.
    ///
    /// # Errors
    ///
    /// Returns [`LedgerPersistError`] when the updated journal cannot be
    /// written; the in-memory marker is already clear.
    pub fn clear_format_pending(&self) -> Result<(), LedgerPersistError> {
        let mut state = self.lock();
        state.format_pending = false;
        self.persist(&state.snapshot())
    }

    /// Reports whether the init volume may have been formatted.
    #[must_use]
    pub fn has_format_pending(&self) -> bool { self.lock().format_pending }
}
