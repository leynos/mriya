//! Durable-state tracking for the ownership ledger.
//!
//! The ledger updates memory before it writes, so a failed journal write still
//! leaves resources visible to cleanup in this process. A caller that must not
//! act on a resource until its record is durable therefore needs to see what
//! the last successful write actually contained. This module keeps that
//! durable view beside the in-memory record and updates it only after the sink
//! accepts a snapshot.

use super::{LedgerState, ResourceLedger};
use crate::ownership::{LedgerEntry, LedgerPersistError, LedgerSnapshot, ResourceKind};

/// The parts of a snapshot the last successful write recorded.
#[derive(Clone, Debug, Default)]
pub(super) struct DurableState {
    /// Entries present in the last snapshot the sink accepted.
    entries: Vec<LedgerEntry>,
    /// Reported root identifier in the last snapshot the sink accepted.
    reported_root_id: Option<String>,
}

impl DurableState {
    /// Replaces the durable state with `snapshot`.
    fn update(&mut self, snapshot: &LedgerSnapshot) {
        self.entries.clone_from(&snapshot.entries);
        self.reported_root_id.clone_from(&snapshot.reported_root_id);
    }
}

impl LedgerState {
    /// Returns the entry for `kind` and `id` in the durable snapshot, if any.
    pub(super) fn durable_entry(&self, kind: ResourceKind, id: &str) -> Option<LedgerEntry> {
        self.durable
            .entries
            .iter()
            .find(|entry| entry.resource.matches(kind, id))
            .cloned()
    }
}

impl ResourceLedger {
    /// Persists `state` through the sink and updates the durable view on
    /// success.
    ///
    /// The durable view changes only after the sink accepts the snapshot, so a
    /// failed write leaves the previous durable state intact even though the
    /// in-memory state already carries the mutation.
    pub(super) fn persist_state(&self, state: &mut LedgerState) -> Result<(), LedgerPersistError> {
        let snapshot = state.snapshot();
        self.persist_snapshot(&snapshot)?;
        state.durable.update(&snapshot);
        Ok(())
    }

    /// Writes `snapshot` through the sink, if one is configured.
    fn persist_snapshot(&self, snapshot: &LedgerSnapshot) -> Result<(), LedgerPersistError> {
        self.sink
            .as_ref()
            .map_or(Ok(()), |sink| sink.persist(snapshot))
    }

    /// Returns the entry for `kind` and `id` in the last durable snapshot.
    ///
    /// A memory-only entry written by a failed persist is not returned, so a
    /// caller can retry recording it before acting on the resource.
    #[must_use]
    pub fn durable_entry(&self, kind: ResourceKind, id: &str) -> Option<LedgerEntry> {
        self.lock().durable_entry(kind, id)
    }

    /// Returns the durable entry for `id` under either volume family.
    ///
    /// An identifier belongs to at most one API family, so searching both lets
    /// a caller check create-time root evidence without first assuming one.
    /// A memory-only entry written by a failed persist is not returned.
    #[must_use]
    pub fn durable_volume(&self, id: &str) -> Option<LedgerEntry> {
        let state = self.lock();
        state
            .durable_entry(ResourceKind::InstanceVolume, id)
            .or_else(|| state.durable_entry(ResourceKind::BlockVolume, id))
    }

    /// Returns the reported root identifier present in the last durable
    /// snapshot.
    ///
    /// A root identifier the create path recorded only in memory after a
    /// failed write is not durable evidence and is not returned.
    #[must_use]
    pub fn durable_reported_root_id(&self) -> Option<String> {
        self.lock().durable.reported_root_id.clone()
    }
}
