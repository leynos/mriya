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

use std::sync::MutexGuard;

use super::{LedgerState, ResourceLedger};
use crate::ownership::{LedgerPersistError, PendingCreate};

impl ResourceLedger {
    /// Records that `pending` is about to be sent to the provider.
    ///
    /// # Parameters
    ///
    /// - `pending`: the provider kind whose create request is about to start.
    ///
    /// # Returns
    ///
    /// `Ok(())` once memory and the journal record the in-flight request.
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
        self.persist_or_restore(&mut state, |guarded| guarded.pending_create = previous)
    }

    /// Clears the in-flight create after its outcome was recorded.
    ///
    /// # Returns
    ///
    /// `Ok(())` once memory and the journal no longer carry the marker.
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
        self.persist_or_restore(&mut state, |guarded| guarded.pending_create = previous)
    }

    /// Returns the create request that may still be in flight.
    ///
    /// # Returns
    ///
    /// The pending provider kind, or `None` when no create is marked.
    #[must_use]
    pub fn pending_create(&self) -> Option<PendingCreate> { self.lock().pending_create }

    /// Returns the volume identifier the run's create response reported as the
    /// server's root, when one was recorded.
    ///
    /// # Returns
    ///
    /// The recorded root identifier, or `None` when no create response
    /// reported one.
    #[must_use]
    pub fn reported_root_id(&self) -> Option<String> { self.lock().reported_root_id.clone() }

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
    /// # Returns
    ///
    /// `Ok(())` once memory and the journal record the marker and identifier.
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
        self.persist_or_restore(&mut state, |guarded| {
            (guarded.format_pending, guarded.format_pending_volume) = previous;
        })
    }

    /// Clears the formatting marker and its volume identifier.
    ///
    /// # Returns
    ///
    /// `Ok(())` once memory and the journal no longer carry either value.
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
        self.persist_or_restore(&mut state, |guarded| {
            (guarded.format_pending, guarded.format_pending_volume) = previous;
        })
    }

    /// Reports whether the init volume may have been formatted.
    ///
    /// This is the compatibility view. A legacy journal sets only the marker,
    /// so this returns `true` while [`ResourceLedger::format_pending_volume`]
    /// returns `None`; recovery then falls back to the first recorded instance
    /// volume, the ordering those journals relied on.
    ///
    /// # Returns
    ///
    /// `true` when formatting may have started, `false` otherwise.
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

    /// Persists that `volume_id`'s attachment request may still commit.
    ///
    /// Call before sending the attachment PATCH so a timeout, crash, or lost
    /// response leaves the uncertainty durable. The in-memory marker is
    /// rolled back if the journal write fails, so the caller must not send the
    /// PATCH.
    ///
    /// # Parameters
    ///
    /// - `volume_id`: cache volume whose attachment is about to be requested.
    ///
    /// # Returns
    ///
    /// `Ok(())` once memory and the journal record the uncertainty.
    ///
    /// # Errors
    ///
    /// Returns [`LedgerPersistError`] when the marker cannot be persisted; the
    /// previous marker is restored.
    pub fn mark_attachment_uncertain(&self, volume_id: &str) -> Result<(), LedgerPersistError> {
        let mut state = self.lock();
        let previous = state.attachment_uncertain.clone();
        state.attachment_uncertain = Some(volume_id.to_owned());
        self.persist_or_restore(&mut state, |guarded| {
            guarded.attachment_uncertain = previous;
        })
    }

    /// Clears the attachment uncertainty once the outcome is safely resolved.
    ///
    /// # Returns
    ///
    /// `Ok(())` once memory and the journal no longer carry the marker.
    ///
    /// # Errors
    ///
    /// Returns [`LedgerPersistError`] when the journal cannot be written; the
    /// previous marker is restored.
    pub fn clear_attachment_uncertain(&self) -> Result<(), LedgerPersistError> {
        let mut state = self.lock();
        let previous = state.attachment_uncertain.clone();
        state.attachment_uncertain = None;
        self.persist_or_restore(&mut state, |guarded| {
            guarded.attachment_uncertain = previous;
        })
    }

    /// Returns the cache volume whose attachment may still commit.
    ///
    /// # Returns
    ///
    /// The volume identifier while uncertainty remains, or `None` when no
    /// attachment is ambiguous.
    #[must_use]
    pub fn attachment_uncertain(&self) -> Option<String> {
        self.lock().attachment_uncertain.clone()
    }

    /// Persists the guarded state, restoring it with `restore` on failure.
    ///
    /// Every marker transition shares one shape: apply the change, write the
    /// snapshot, and roll the change back so the in-memory marker keeps
    /// describing the last durable transition. Keeping the shape in one place
    /// means each transition cannot forget its rollback.
    pub(super) fn persist_or_restore(
        &self,
        state: &mut MutexGuard<'_, LedgerState>,
        restore: impl FnOnce(&mut LedgerState),
    ) -> Result<(), LedgerPersistError> {
        let snapshot = state.snapshot();
        match self.persist(&snapshot) {
            Ok(()) => Ok(()),
            Err(error) => {
                restore(state);
                Err(error)
            }
        }
    }
}
