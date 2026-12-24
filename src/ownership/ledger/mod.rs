//! The ownership ledger: a shared, persistable record of provider resources.
//!
//! Mutators come in two forms. The durable form (`record`, `replace_entries`,
//! `restore_snapshot`, `mark_outcome_unknown`, `mark_root_unproven`,
//! `resolve_unproven_root`, `settle_unproven_root_removed`,
//! `record_unproven_creation_durable`, and
//! `record_reconciled_creation_durable`)
//! returns [`LedgerPersistError`] when the sink cannot write, leaving the
//! caller to decide whether continuing is safe. The deliberately tolerant form
//! adds a `_tolerant` suffix and collects the same failure in
//! [`ResourceLedger::warnings`], for a caller that has already chosen to carry
//! on. Every mutator updates memory before it writes, so cleanup in this
//! process still sees the recorded resources after either kind of failure.

use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use super::{
    journal::{LedgerEntry, LedgerSnapshot},
    sink::{LedgerPersistError, LedgerSink},
    types::{AllocationScope, AllocationTag, Disposition, ResourceRef},
    unaccounted::UnaccountedPublicAddress,
};

mod durability;
mod pending;
mod public_addresses;
mod queries;
mod record;
mod root_resolution;
mod tolerant;

use durability::DurableState;

use super::pending::PendingCreate;

/// Result of asking the ledger to remove its durable journal.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ClearOutcome {
    /// The journal was removed, or no journal was ever written.
    Cleared,
    /// The journal was kept because an allocation outcome is unknown, so the
    /// tag is still the only durable correlation with the provider.
    KeptUnknownOutcome,
}

/// Mutable ledger contents guarded by the ledger's mutex.
#[expect(
    clippy::struct_excessive_bools,
    reason = "each uncertainty flag records an independent condition"
)]
#[derive(Debug)]
pub(super) struct LedgerState {
    /// Correlation tag shared by every recorded resource.
    tag: AllocationTag,
    /// Zone and project that bound the records.
    scope: AllocationScope,
    /// Resources recorded so far.
    entries: Vec<LedgerEntry>,
    /// Non-fatal persistence failures collected while recording.
    warnings: Vec<String>,
    /// Whether a provider allocation may exist without a recorded identifier.
    outcome_unknown: bool,
    /// The create request currently in flight, if any.
    pending_create: Option<PendingCreate>,
    /// Whether formatting the init volume may have started.
    format_pending: bool,
    /// Identifier of the cache volume whose formatting may have started.
    format_pending_volume: Option<String>,
    /// Volume identifier the run's create response reported as the root.
    reported_root_id: Option<String>,
    /// Cache volume whose attachment outcome is still uncertain.
    attachment_uncertain: Option<String>,
    /// Whether a recovered create response left its create-time root unproven.
    root_unproven: bool,
    /// Whether a create response reported an unaccounted public address.
    public_addresses_unaccounted: bool,
    /// Every public address the create response reported that could not be
    /// accounted for.
    unaccounted_public_addresses: Vec<UnaccountedPublicAddress>,
    /// Parts of the last snapshot the sink accepted.
    durable: DurableState,
}

impl LedgerState {
    /// Replaces or appends an entry for `resource`.
    fn upsert(&mut self, resource: ResourceRef, disposition: Disposition) {
        if let Some(existing) = self
            .entries
            .iter_mut()
            .find(|entry| entry.resource.matches(resource.kind(), resource.id()))
        {
            existing.resource = resource;
            existing.disposition = disposition;
            return;
        }
        self.entries.push(LedgerEntry::new(resource, disposition));
    }

    /// Builds the snapshot persisted by the sink.
    fn snapshot(&self) -> LedgerSnapshot {
        LedgerSnapshot {
            allocation: self.tag.clone(),
            scope: self.scope.clone(),
            entries: self.entries.clone(),
            outcome_unknown: self.outcome_unknown,
            pending_create: self.pending_create,
            format_pending: self.format_pending,
            format_pending_volume: self.format_pending_volume.clone(),
            reported_root_id: self.reported_root_id.clone(),
            attachment_uncertain: self.attachment_uncertain.clone(),
            root_unproven: self.root_unproven,
            public_addresses_unaccounted: self.public_addresses_unaccounted,
            unaccounted_public_addresses: self.unaccounted_public_addresses.clone(),
        }
    }
}

/// Cloneable, thread-safe record of the resources one allocation owns.
#[derive(Clone, Debug)]
pub struct ResourceLedger {
    /// Shared ledger contents.
    state: Arc<Mutex<LedgerState>>,
    /// Optional durable sink, invoked on every mutation.
    sink: Option<Arc<dyn LedgerSink>>,
}

impl ResourceLedger {
    /// Creates an in-memory ledger with a freshly generated allocation tag.
    #[must_use]
    pub fn in_memory(scope: AllocationScope) -> Self {
        Self::with_tag(scope, AllocationTag::generate(), None)
    }

    /// Creates a ledger that persists every mutation through `sink`.
    ///
    /// No initial write is performed: call [`ResourceLedger::persist_initial`]
    /// before the first provider request so a create that is interrupted
    /// mid-flight still has a journal naming its tag.
    ///
    /// # Parameters
    ///
    /// - `scope`: the zone and project every recorded resource belongs to.
    /// - `sink`: durable destination written on every mutation.
    ///
    /// # Returns
    ///
    /// An empty ledger with a freshly generated allocation tag.
    #[must_use]
    pub fn with_sink(scope: AllocationScope, sink: Arc<dyn LedgerSink>) -> Self {
        Self::with_tag(scope, AllocationTag::generate(), Some(sink))
    }

    /// Creates a ledger with an explicit tag, used when recovering a journal.
    #[must_use]
    pub fn with_tag(
        scope: AllocationScope,
        tag: AllocationTag,
        sink: Option<Arc<dyn LedgerSink>>,
    ) -> Self {
        Self {
            state: Arc::new(Mutex::new(LedgerState {
                tag,
                scope,
                entries: Vec::new(),
                warnings: Vec::new(),
                outcome_unknown: false,
                pending_create: None,
                format_pending: false,
                format_pending_volume: None,
                reported_root_id: None,
                attachment_uncertain: None,
                root_unproven: false,
                public_addresses_unaccounted: false,
                unaccounted_public_addresses: Vec::new(),
                durable: DurableState::default(),
            })),
            sink,
        }
    }

    /// Returns the allocation tag shared by this ledger's resources.
    #[must_use]
    pub fn tag(&self) -> AllocationTag { self.lock().tag.clone() }

    /// Returns the zone and project this ledger is scoped to.
    #[must_use]
    pub fn scope(&self) -> AllocationScope { self.lock().scope.clone() }

    /// Writes the current (possibly empty) snapshot before any provider
    /// request is made.
    ///
    /// # Errors
    ///
    /// Returns [`LedgerPersistError`] when the initial snapshot cannot be
    /// written; the caller must not contact the provider in that case.
    pub fn persist_initial(&self) -> Result<(), LedgerPersistError> {
        // The lock is held across the write so a concurrent mutation cannot
        // publish a newer snapshot that this initial write then overwrites.
        let mut state = self.lock();
        self.persist_state(&mut state)
    }

    /// Records `resource` with `disposition`, replacing an earlier entry for
    /// the same resource, and reports whether the change reached the journal.
    ///
    /// A persistence failure does not lose the in-memory record: cleanup can
    /// still act on it during this process. A caller for which durability
    /// matters must handle the error; a deliberate best-effort caller uses
    /// [`ResourceLedger::record_tolerant`].
    ///
    /// # Parameters
    ///
    /// - `resource`: the allocation to record.
    /// - `disposition`: what cleanup may do with it.
    ///
    /// # Errors
    ///
    /// Returns [`LedgerPersistError`] when the snapshot cannot be written. The
    /// in-memory record is still updated, so this process can clean it up.
    pub fn record(
        &self,
        resource: ResourceRef,
        disposition: Disposition,
    ) -> Result<(), LedgerPersistError> {
        // The snapshot is taken and written while the lock is held, so two
        // clones cannot publish an older snapshot after a newer one. The lock
        // covers one small file write; correctness beats that contention.
        let mut state = self.lock();
        state.upsert(resource, disposition);
        self.persist_state(&mut state)
    }

    /// Replaces the recorded entries with `entries`.
    ///
    /// Recovery uses this after rediscovering resources from provider
    /// metadata, so a journal that never learned an identifier is corrected
    /// before cleanup runs. A deliberate best-effort caller uses
    /// [`ResourceLedger::replace_entries_tolerant`] instead.
    ///
    /// # Parameters
    ///
    /// - `entries`: the complete recorded set.
    ///
    /// # Errors
    ///
    /// Returns [`LedgerPersistError`] when the snapshot cannot be written. The
    /// in-memory entries are still replaced.
    pub fn replace_entries(&self, entries: Vec<LedgerEntry>) -> Result<(), LedgerPersistError> {
        let mut state = self.lock();
        state.entries = entries;
        self.persist_state(&mut state)
    }

    /// Restores a recovered snapshot in one state update.
    ///
    /// Entries and the unknown-outcome flag are written together, so a journal
    /// can never be left with the entries restored but the flag lost: that
    /// combination would skip the reconciliation an unknown outcome needs. A
    /// deliberate best-effort caller uses
    /// [`ResourceLedger::restore_snapshot_tolerant`] instead.
    ///
    /// # Parameters
    ///
    /// - `restored`: the snapshot read from the journal.
    ///
    /// # Errors
    ///
    /// Returns [`LedgerPersistError`] when the restored snapshot cannot be
    /// written. The in-memory state is still restored.
    pub fn restore_snapshot(&self, restored: LedgerSnapshot) -> Result<(), LedgerPersistError> {
        let mut state = self.lock();
        state.entries = restored.entries;
        state.outcome_unknown = restored.outcome_unknown;
        state.pending_create = restored.pending_create;
        state.format_pending = restored.format_pending;
        state.format_pending_volume = restored.format_pending_volume;
        state.reported_root_id = restored.reported_root_id;
        state.attachment_uncertain = restored.attachment_uncertain;
        state.root_unproven = restored.root_unproven;
        state.public_addresses_unaccounted = restored.public_addresses_unaccounted
            || !restored.unaccounted_public_addresses.is_empty();
        // A journal written before per-address entries were recorded carries
        // only the guard, and one written by an earlier build recorded a
        // malformed address field as a single unidentified entry. Neither
        // establishes how many addresses were reported, so both are kept
        // unresolved as an unknown count until an operator confirms removal.
        let mut unaccounted: Vec<UnaccountedPublicAddress> = restored
            .unaccounted_public_addresses
            .into_iter()
            .map(|entry| match entry {
                UnaccountedPublicAddress::Unidentified => UnaccountedPublicAddress::UnknownCount,
                other => other,
            })
            .collect();
        if restored.public_addresses_unaccounted && unaccounted.is_empty() {
            unaccounted.push(UnaccountedPublicAddress::UnknownCount);
        }
        state.unaccounted_public_addresses = unaccounted;
        self.persist_state(&mut state)
    }

    /// Removes the durable journal after verified cleanup.
    ///
    /// The removal is skipped while an allocation outcome is unknown, because
    /// the tag is then the only durable correlation with the provider.
    ///
    /// # Returns
    ///
    /// [`ClearOutcome::Cleared`] when the journal is gone, including when none
    /// existed, and [`ClearOutcome::KeptUnknownOutcome`] when the unknown
    /// outcome kept it. A caller that reports the journal must inspect this
    /// outcome rather than treating `Ok` as proof of removal; the path is still
    /// available through [`ResourceLedger::journal_path`] in the kept case.
    ///
    /// # Errors
    ///
    /// Returns [`LedgerPersistError`] when the journal exists but cannot be
    /// removed; the caller must then report the journal path so `mriya
    /// recover` can find it.
    pub fn clear_journal(&self) -> Result<ClearOutcome, LedgerPersistError> {
        // Keep the lock across the sink call so a concurrent
        // `mark_outcome_unknown` cannot persist a journal that this clear then
        // removes. Holding it also orders the unknown-outcome check before any
        // later mutation can publish a snapshot.
        let state = self.lock();
        if state.outcome_unknown {
            return Ok(ClearOutcome::KeptUnknownOutcome);
        }
        self.sink
            .as_ref()
            .map_or(Ok(ClearOutcome::Cleared), |sink| {
                sink.clear().map(|()| ClearOutcome::Cleared)
            })
    }

    /// Marks that a provider allocation may exist without a recorded
    /// identifier, and persists that fact.
    ///
    /// The flag survives a restart because it is part of the journal record:
    /// `mriya recover` must know that the journal cannot be cleared until the
    /// tag has been reconciled. A deliberate best-effort caller uses
    /// [`ResourceLedger::mark_outcome_unknown_tolerant`] instead.
    ///
    /// # Errors
    ///
    /// Returns [`LedgerPersistError`] when the updated record cannot be
    /// written. The in-memory flag is still set.
    pub fn mark_outcome_unknown(&self) -> Result<(), LedgerPersistError> {
        let mut state = self.lock();
        state.outcome_unknown = true;
        self.persist_state(&mut state)
    }

    /// Clears the unknown-outcome flag after a verified reconciliation.
    ///
    /// # Errors
    ///
    /// Returns [`LedgerPersistError`] when the updated record cannot be
    /// written; the journal must then be kept.
    pub fn resolve_outcome(&self) -> Result<(), LedgerPersistError> {
        let mut state = self.lock();
        state.outcome_unknown = false;
        self.persist_state(&mut state)
    }

    /// Reports whether an allocation outcome is unknown.
    #[must_use]
    pub fn has_unknown_outcome(&self) -> bool { self.lock().outcome_unknown }

    /// Marks that the create-time root volume could not be proven, and
    /// persists that fact.
    ///
    /// The flag survives a restart because it is part of the journal record:
    /// immediate cleanup and `mriya recover` must keep an owned server
    /// undeleted while this is set.
    ///
    /// # Errors
    ///
    /// Returns [`LedgerPersistError`] when the updated record cannot be
    /// written. The in-memory flag is still set.
    pub fn mark_root_unproven(&self) -> Result<(), LedgerPersistError> {
        let mut state = self.lock();
        state.root_unproven = true;
        self.persist_state(&mut state)
    }

    /// Reports whether a recovered create left its create-time root unproven.
    #[must_use]
    pub fn has_unproven_root(&self) -> bool { self.lock().root_unproven }

    /// Locks the ledger, recovering the contents if a panic poisoned the lock.
    ///
    /// A poisoned ledger still holds the authoritative record of what was
    /// allocated, so discarding it would leak resources. Recovering the guard
    /// keeps cleanup able to act on it.
    fn lock(&self) -> MutexGuard<'_, LedgerState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
}
