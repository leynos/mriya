//! Durable recording transitions for the ownership ledger.
//!
//! These methods return a persistence failure to a caller whose next step is
//! unsafe unless the allocation is durably recorded. They complement
//! [`ResourceLedger::record`], which reports the same failure as
//! [`LedgerPersistError`](crate::ownership::LedgerPersistError), and the
//! tolerant mutators that collect it as a warning.

use super::{LedgerState, ResourceLedger};
use crate::ownership::{CreateGuards, Disposition, LedgerError, ResourceKind, ResourceRef};

/// Applies a whole batch of entries before the caller's single snapshot write.
fn upsert_entries(state: &mut LedgerState, entries: Vec<(ResourceRef, Disposition)>) {
    for (resource, disposition) in entries {
        state.upsert(resource, disposition);
    }
}

impl ResourceLedger {
    /// Records `resource` and reports whether the change reached the journal.
    ///
    /// This is the [`LedgerError`]-typed form of [`ResourceLedger::record`],
    /// for a caller whose next step is unsafe unless the allocation is durably
    /// recorded.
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
        self.record(resource, disposition)
            .map_err(|err| LedgerError::Persist {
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
        upsert_entries(&mut state, entries);
        self.persist_state(&mut state)
            .map_err(|err| LedgerError::Persist {
                message: err.message,
            })
    }

    /// Records every entry of `entries` together with the create-reported root
    /// volume identifier, persisting them in one snapshot.
    ///
    /// The root identifier is create-time evidence: cleanup uses it to tell
    /// the root the provider created with this run's server from a different
    /// volume later occupying the same attachment slot. Recording both in one
    /// snapshot means a crash cannot leave the allocation recorded without the
    /// evidence that identifies its root. Once recorded, that evidence is
    /// never replaced: a later observation that omits the attachment map or
    /// reports another volume in slot `"0"` cannot rewrite it.
    ///
    /// # Parameters
    ///
    /// - `entries`: the resources to upsert, each with its disposition.
    /// - `reported_root_id`: the volume identifier the create response reported as the server's
    ///   root, when it reported one.
    ///
    /// # Returns
    ///
    /// `Ok(())` once memory and the journal agree.
    ///
    /// # Errors
    ///
    /// Returns [`LedgerError::Persist`] when the single journal write fails; all
    /// entries and the root identifier are still present in memory.
    pub fn record_creation_durable(
        &self,
        entries: Vec<(ResourceRef, Disposition)>,
        reported_root_id: Option<&str>,
    ) -> Result<(), LedgerError> {
        self.record_creation_with_guards_durable(entries, reported_root_id, CreateGuards::default())
    }

    /// Records every entry of `entries` together with the create-time
    /// uncertainty guards, persisting them in one snapshot.
    ///
    /// The server entries, the create-reported root identifier, the
    /// unproven-root marker, and the address-uncertainty guard become durable
    /// in the same write. A cancellation or crash therefore cannot leave the
    /// server recorded without the markers that keep cleanup from deleting the
    /// only route to its root or an unaccounted public address.
    ///
    /// # Parameters
    ///
    /// - `entries`: the resources to upsert, each with its disposition.
    /// - `reported_root_id`: the volume identifier the create response reported as the server's
    ///   root, when it reported one.
    /// - `guards`: the create-time uncertainty guards to record in the same snapshot.
    ///
    /// # Returns
    ///
    /// `Ok(())` once memory and the journal agree.
    ///
    /// # Errors
    ///
    /// Returns [`LedgerError::Persist`] when the single journal write fails; all
    /// entries and guards are still present in memory.
    pub(crate) fn record_creation_with_guards_durable(
        &self,
        entries: Vec<(ResourceRef, Disposition)>,
        reported_root_id: Option<&str>,
        guards: CreateGuards,
    ) -> Result<(), LedgerError> {
        let mut state = self.lock();
        upsert_entries(&mut state, entries);
        if state.reported_root_id.is_none()
            && let Some(root_id) = reported_root_id
        {
            state.reported_root_id = Some(root_id.to_owned());
        }
        state.root_unproven |= guards.root_unproven;
        for address in guards.unaccounted_public_addresses {
            let is_known_id = address.id().is_some_and(|id| {
                state
                    .unaccounted_public_addresses
                    .iter()
                    .any(|held| held.id() == Some(id))
            });
            if !is_known_id {
                state.unaccounted_public_addresses.push(address);
            }
        }
        state.public_addresses_unaccounted |= !state.unaccounted_public_addresses.is_empty();
        self.persist_state(&mut state)
            .map_err(|err| LedgerError::Persist {
                message: err.message,
            })
    }

    /// Records every entry of `entries` together with the unproven-root
    /// marker, persisting them in one snapshot.
    ///
    /// Used when a recovered create left its create-time root unidentified:
    /// the server and the marker that keeps cleanup from deleting it become
    /// durable in the same write. A cancellation or crash therefore cannot
    /// leave the server recorded without that protection. The marker is set
    /// before the write, so cleanup in this process still honours it after a
    /// persistence failure.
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
    /// entries and the unproven-root marker are still present in memory.
    ///
    /// # Examples
    ///
    /// ```ignore
    /// ledger
    ///     .record_unproven_creation_durable(vec![(
    ///         ResourceRef::server("srv-1", "fr-par-1"),
    ///         Disposition::Owned,
    ///     )])
    ///     .expect("the journal accepts the recovered server");
    /// assert!(ledger.has_unproven_root());
    /// ```
    pub fn record_unproven_creation_durable(
        &self,
        entries: Vec<(ResourceRef, Disposition)>,
    ) -> Result<(), LedgerError> {
        self.record_creation_with_guards_durable(
            entries,
            None,
            CreateGuards {
                root_unproven: true,
                ..CreateGuards::default()
            },
        )
    }

    /// Records a server found by tag reconciliation, marking its root unproven
    /// unless create-time root evidence is already known.
    ///
    /// A tag proves the server was allocated for this run, but it cannot prove
    /// which volume was the create-time root. Recording the server entries and
    /// the unproven-root marker in one snapshot therefore keeps cleanup from
    /// deleting the server before that root is accounted for. When a reported
    /// root identifier is already recorded, that evidence is preserved and no
    /// marker is added.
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
    /// Returns [`LedgerError::Persist`] when the single journal write fails;
    /// every entry and the marker remain present in memory.
    pub fn record_reconciled_creation_durable(
        &self,
        entries: Vec<(ResourceRef, Disposition)>,
    ) -> Result<(), LedgerError> {
        let mut state = self.lock();
        for (resource, disposition) in entries {
            state.upsert(resource, disposition);
        }
        if state.reported_root_id.is_none() {
            state.root_unproven = true;
        }
        self.persist_state(&mut state)
            .map_err(|err| LedgerError::Persist {
                message: err.message,
            })
    }

    /// Changes the disposition recorded for an already-recorded resource.
    ///
    /// # Parameters
    ///
    /// - `kind`: resource kind of the already-recorded entry.
    /// - `id`: provider identifier of the already-recorded entry.
    /// - `disposition`: the new disposition to record.
    ///
    /// # Returns
    ///
    /// `Ok(())` once memory and the journal record the new disposition.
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
        self.persist_state(&mut state)
            .map_err(|err| LedgerError::Persist {
                message: err.message,
            })
    }
}
