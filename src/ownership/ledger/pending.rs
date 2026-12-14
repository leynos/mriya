//! In-flight create and init-format markers for the ownership ledger.
//!
//! These transitions must be durable before the provider call or format they
//! guard, so they live beside the ledger rather than in the recovery journal.
//! A transition whose write fails is rolled back in memory: the guarded action
//! never starts, so leaving the marker set would make a later recovery treat an
//! allocation or format as started when it was not.
//!
//! The format marker also names the cache volume whose formatting may have
//! started, so recovery promotes exactly that volume instead of inferring it
//! from the order entries were recorded. Journals written before the name was
//! recorded carry the marker alone; recovery keeps a compatibility fallback
//! for those.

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

    /// Records that formatting `volume_id` may start.
    ///
    /// The identifier is stored beside the marker so recovery promotes exactly
    /// the cache volume whose formatting began. A journal written before the
    /// identifier was recorded carries the marker alone; recovery falls back
    /// to the first recorded instance volume for those.
    ///
    /// # Parameters
    ///
    /// - `volume_id`: provider identifier of the cache volume about to be formatted.
    ///
    /// # Errors
    ///
    /// Returns [`LedgerPersistError`] when the journal cannot record the
    /// transition; the caller must not format the volume. The previous
    /// in-memory marker is restored, so it still describes the last durable
    /// transition.
    pub fn mark_format_pending(&self, volume_id: &str) -> Result<(), LedgerPersistError> {
        let mut state = self.lock();
        let previous = (state.format_pending, state.format_pending_volume.clone());
        state.format_pending = true;
        state.format_pending_volume = Some(volume_id.to_owned());
        let snapshot = state.snapshot();
        match self.persist(&snapshot) {
            Ok(()) => Ok(()),
            Err(error) => {
                (state.format_pending, state.format_pending_volume) = previous;
                Err(error)
            }
        }
    }

    /// Clears the formatting marker and its volume identifier.
    ///
    /// # Errors
    ///
    /// Returns [`LedgerPersistError`] when the updated journal cannot be
    /// written; the previous in-memory marker is restored, so it still
    /// describes the last durable transition.
    pub fn clear_format_pending(&self) -> Result<(), LedgerPersistError> {
        let mut state = self.lock();
        let previous = (state.format_pending, state.format_pending_volume.clone());
        state.format_pending = false;
        state.format_pending_volume = None;
        let snapshot = state.snapshot();
        match self.persist(&snapshot) {
            Ok(()) => Ok(()),
            Err(error) => {
                (state.format_pending, state.format_pending_volume) = previous;
                Err(error)
            }
        }
    }

    /// Reports whether the init volume may have been formatted.
    ///
    /// This is the compatibility view. A legacy journal sets only the marker,
    /// so this returns `true` while [`ResourceLedger::format_pending_volume`]
    /// returns `None`; recovery then falls back to the first recorded instance
    /// volume, the ordering those journals relied on.
    #[must_use]
    pub fn has_format_pending(&self) -> bool { self.lock().format_pending }

    /// Returns the cache volume whose formatting may have started.
    ///
    /// # Returns
    ///
    /// The identifier recorded with the marker, or `None` when no marker is
    /// set or the journal is a legacy one that carries the marker alone. The
    /// caller must check [`ResourceLedger::has_format_pending`] first; this
    /// accessor reports only the identifier that was recorded.
    #[must_use]
    pub fn format_pending_volume(&self) -> Option<String> {
        self.lock().format_pending_volume.clone()
    }
}
