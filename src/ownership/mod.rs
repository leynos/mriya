//! Thread-safe ownership ledger and its durable persistence port.
//!
//! A [`ResourceLedger`] records each provider allocation as soon as the
//! provider confirms it. Cleanup then works from the ledger rather than from a
//! single instance handle, so a partially provisioned run still knows what it
//! created.
//!
//! Persistence is guaranteed only for the initial write: a failed
//! [`ResourceLedger::persist_initial`] stops the caller before any provider
//! request. Later mutations attempt a write under the ledger lock and keep the
//! in-memory record either way, so cleanup in this process still sees what it
//! allocated. The failure is type-visible: `record`, `replace_entries`,
//! `restore_snapshot`, and `mark_outcome_unknown` return
//! [`LedgerPersistError`], while `promote` reports [`LedgerError::Persist`].
//!
//! A caller for which the write is critical must handle that error rather than
//! continue. Where continued execution is deliberate — recovery or cleanup
//! that keeps the journal for a later attempt, or an error path already
//! reporting a primary failure — the matching `_tolerant` mutator
//! (`record_tolerant`, `replace_entries_tolerant`,
//! `restore_snapshot_tolerant`, and `mark_outcome_unknown_tolerant`) collects
//! the failure in [`ResourceLedger::warnings`] instead, making the choice
//! explicit at the call site. A crash after a failed write can still lose a
//! record that this process knows about, which is why `mriya init` refuses to
//! continue when the retention of a formatted volume cannot be persisted.

mod guard;
mod journal;
mod ledger;
mod pending;
mod policy;
mod recovery;
mod sink;
mod unaccounted;

pub(crate) use guard::CreateGuards;
pub use journal::{LedgerEntry, LedgerSnapshot};
pub use ledger::{ClearOutcome, ResourceLedger};
pub use pending::PendingCreate;
pub use policy::{
    VolumeRole,
    classify_unrecorded_ip,
    classify_unrecorded_volume,
    is_proven_allocation_root,
};
pub use recovery::{JournalRef, RecoveryHint};
pub use sink::{LedgerError, LedgerPersistError, LedgerSink};
pub use types::{
    ALLOCATION_TAG_PREFIX,
    AllocationScope,
    AllocationTag,
    Disposition,
    ResourceKind,
    ResourceRef,
    StorageFamily,
};
pub use unaccounted::UnaccountedPublicAddress;

mod types;

#[cfg(test)]
mod tests;
