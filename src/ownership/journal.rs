//! Ledger entries and the point-in-time snapshot shared with recovery.
//!
//! A snapshot records the resources one allocation owns, the dispositions
//! claimed for them, and the in-flight markers that say which provider actions
//! may already have started. These are in-memory domain records: the on-disk
//! journal schema is owned by the recovery adapter, which translates to and
//! from this shape, so a change to the persistence format cannot leak into the
//! ownership model.

use super::{
    pending::PendingCreate,
    types::{AllocationScope, AllocationTag, Disposition, ResourceRef},
    unaccounted::UnaccountedPublicAddress,
};

/// One resource recorded in a ledger, with the disposition claimed for it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct LedgerEntry {
    /// The resource itself.
    pub resource: ResourceRef,
    /// How mriya came to hold it.
    pub disposition: Disposition,
}

impl LedgerEntry {
    /// Creates an entry from a resource and its disposition.
    #[must_use]
    pub const fn new(resource: ResourceRef, disposition: Disposition) -> Self {
        Self {
            resource,
            disposition,
        }
    }

    /// Reports whether cleanup may delete this entry's resource.
    #[must_use]
    pub const fn is_deletable(&self) -> bool { self.disposition.is_deletable() }
}

/// Point-in-time copy of a ledger, as persisted to a recovery journal.
///
/// The flags are independent uncertainty markers, not states of one machine.
#[expect(
    clippy::struct_excessive_bools,
    reason = "each uncertainty flag records an independent condition"
)]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct LedgerSnapshot {
    /// Correlation tag shared by the recorded resources.
    pub allocation: AllocationTag,
    /// Zone and project that bound the records.
    pub scope: AllocationScope,
    /// Resources recorded so far.
    pub entries: Vec<LedgerEntry>,
    /// Whether an allocation may exist without a recorded identifier.
    pub outcome_unknown: bool,
    /// The create request currently in flight, if any.
    pub pending_create: Option<PendingCreate>,
    /// Whether formatting the init volume may have started. Recovery preserves
    /// the volume while this is set, because it may already hold user data.
    ///
    /// A journal written before [`LedgerSnapshot::format_pending_volume`]
    /// existed carries only this flag; recovery then falls back to the first
    /// recorded instance volume, the ordering those journals relied on.
    pub format_pending: bool,
    /// Identifier of the cache volume whose formatting may have started.
    ///
    /// Recovery promotes exactly this volume when it is present, so the order
    /// in which entries were recorded cannot select the wrong one. The field
    /// stays absent in journals written before it existed; those carry
    /// [`LedgerSnapshot::format_pending`] alone.
    pub format_pending_volume: Option<String>,
    /// Volume identifier this run's create response reported as the server's
    /// root, when one was reported.
    ///
    /// Cleanup uses this create-time evidence to tell the run's own root from
    /// a different volume that later occupies the same attachment slot. A
    /// journal written before this field existed carries `None`, and cleanup
    /// falls back to reconciliation by the run's allocation tag.
    pub reported_root_id: Option<String>,
    /// Cache volume whose attachment request may still commit, if any.
    ///
    /// Cleanup and recovery must not delete the server while this is set and
    /// the volume is not observed attached; once the volume is observed
    /// attached and detached, the uncertainty is resolved.
    pub attachment_uncertain: Option<String>,
    /// Whether a recovered create response carried no usable root volume, so
    /// the create-time root could never be proven.
    ///
    /// Cleanup and recovery refuse to delete an owned server while this is
    /// set: deleting the server would lose the only route to a root whose
    /// identity this run never learned.
    pub root_unproven: bool,
    /// Whether a create response reported a public address that could not be
    /// accounted for or whose allocation type could not be verified.
    ///
    /// Cleanup and recovery refuse to delete an owned server while this is
    /// set: the unaccounted address may survive server deletion without a
    /// recorded identifier for cleanup to release.
    pub public_addresses_unaccounted: bool,
    /// Every public address the create response reported that could not be
    /// accounted for.
    ///
    /// The guard clears only after each entry is resolved, either by an
    /// operator-verified identifier or by confirmed removal. Unresolved
    /// identified entries stay borrowed and are never deleted by cleanup.
    pub unaccounted_public_addresses: Vec<UnaccountedPublicAddress>,
}
