//! Ledger entries and the point-in-time snapshot persisted to a journal.
//!
//! A snapshot records the resources one allocation owns, the dispositions
//! claimed for them, and the in-flight markers that say which provider actions
//! may already have started. It is the shape recovery reads back and rewrites.

use serde::{Deserialize, Serialize};

use super::{
    pending::PendingCreate,
    types::{AllocationScope, AllocationTag, Disposition, ResourceRef},
};

/// One resource recorded in a ledger, with the disposition claimed for it.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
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
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct LedgerSnapshot {
    /// Correlation tag shared by the recorded resources.
    pub allocation: AllocationTag,
    /// Zone and project that bound the records.
    pub scope: AllocationScope,
    /// Resources recorded so far.
    pub entries: Vec<LedgerEntry>,
    /// Whether an allocation may exist without a recorded identifier.
    #[serde(default)]
    pub outcome_unknown: bool,
    /// The create request currently in flight, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pending_create: Option<PendingCreate>,
    /// Whether formatting the init volume may have started. Recovery preserves
    /// the volume while this is set, because it may already hold user data.
    ///
    /// A journal written before [`LedgerSnapshot::format_pending_volume`]
    /// existed carries only this flag; recovery then falls back to the first
    /// recorded instance volume, the ordering those journals relied on.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub format_pending: bool,
    /// Identifier of the cache volume whose formatting may have started.
    ///
    /// Recovery promotes exactly this volume when it is present, so the order
    /// in which entries were recorded cannot select the wrong one. The field
    /// stays absent in journals written before it existed; those carry
    /// [`LedgerSnapshot::format_pending`] alone.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub format_pending_volume: Option<String>,
}
