//! The on-disk journal schema and its translation to the ownership domain.
//!
//! The ownership module holds the ledger's in-memory types and knows nothing
//! about JSON. This module owns the persistence format: it defines the record
//! that is written, keeps its field names and defaults stable so journals from
//! earlier builds still decode, and converts explicitly in both directions.
//!
//! Only the snapshot and entry *wrappers* are decoupled from the domain. The
//! leaf types they carry — [`ResourceRef`], [`Disposition`],
//! [`AllocationTag`], and [`PendingCreate`] — keep their own `serde` derives,
//! so a change to one of them is a schema change: a renamed variant or field
//! alters the on-disk journal without touching this module. Any such change
//! needs a schema version bump and an updated
//! [`schema`](super::tests::schema) test, which pins the leaf encodings.
//!
//! [`Disposition`]: crate::ownership::Disposition
//! [`PendingCreate`]: crate::ownership::PendingCreate

use serde::{Deserialize, Serialize};

use crate::{
    ownership::{
        AllocationScope,
        AllocationTag,
        LedgerEntry,
        LedgerSnapshot,
        PendingCreate,
        ResourceRef,
    },
    recovery::ProcessIdentity,
};

/// One resource recorded in a journal file.
///
/// The shape mirrors [`LedgerEntry`], and the resource keeps its domain type
/// because [`ResourceRef`] serializes to exactly the fields this format needs.
/// Only the snapshot and entry wrappers are duplicated here, which is enough to
/// keep the on-disk schema out of the domain module while leaving the field
/// types a caller reads unchanged.
///
/// Neither field is a private copy: [`ResourceRef`] and
/// [`Disposition`](crate::ownership::Disposition) serialize themselves, so a
/// change to either is a change to this record's on-disk shape. See the module
/// documentation.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct JournalEntry {
    /// The resource itself.
    pub resource: ResourceRef,
    /// How mriya came to hold it.
    pub disposition: crate::ownership::Disposition,
}

impl From<&LedgerEntry> for JournalEntry {
    fn from(entry: &LedgerEntry) -> Self {
        Self {
            resource: entry.resource.clone(),
            disposition: entry.disposition,
        }
    }
}

impl From<&JournalEntry> for LedgerEntry {
    fn from(entry: &JournalEntry) -> Self { Self::new(entry.resource.clone(), entry.disposition) }
}

/// Contents of one journal file.
///
/// The field names, the `serde(default)` behaviour, and the omission rules are
/// the on-disk contract: a journal written by an earlier build decodes into
/// this type, and a rewritten journal keeps the same bytes for the same
/// snapshot. Do not reorder or rename a field without a schema version bump.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct JournalRecord {
    /// Schema version of this record.
    pub version: u32,
    /// Correlation tag shared by the recorded resources.
    pub allocation: AllocationTag,
    /// Zone and project that bound the records.
    pub scope: AllocationScope,
    /// Resources recorded when the snapshot was taken.
    pub entries: Vec<JournalEntry>,
    /// Whether an allocation may exist without a recorded identifier.
    ///
    /// A journal with this set must not be removed until `mriya recover` has
    /// reconciled the tag, because the allocation may still appear.
    #[serde(default)]
    pub outcome_unknown: bool,
    /// The create request currently in flight, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pending_create: Option<PendingCreate>,
    /// Whether formatting the init volume may have started.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub format_pending: bool,
    /// Identifier of the cache volume whose formatting may have started.
    ///
    /// Absent in journals written before the field existed; those carry only
    /// [`JournalRecord::format_pending`] and recovery falls back to the first
    /// recorded instance volume.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub format_pending_volume: Option<String>,
    /// Volume identifier the run's create response reported as the root.
    ///
    /// Absent in journals written before the field existed; cleanup then falls
    /// back to reconciliation by the run's allocation tag.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reported_root_id: Option<String>,
    /// Process that owns this journal, when it could be identified.
    ///
    /// Recovery refuses to clean a journal whose owner is still running: a live
    /// `mriya run` rewrites its journal after each allocation, and cleaning it
    /// from underneath would delete the resources the run is using. On a host
    /// without `/proc` the owner stays `None`; such a journal may still be
    /// live, so recovery keeps it unless the operator passes `--force`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner: Option<ProcessIdentity>,
}

impl JournalRecord {
    /// Builds a journal file from a ledger snapshot.
    ///
    /// The version is supplied by the adapter, which owns the schema marker.
    #[must_use]
    pub fn from_snapshot(version: u32, snapshot: &LedgerSnapshot) -> Self {
        Self {
            version,
            allocation: snapshot.allocation.clone(),
            scope: snapshot.scope.clone(),
            entries: snapshot.entries.iter().map(JournalEntry::from).collect(),
            outcome_unknown: snapshot.outcome_unknown,
            pending_create: snapshot.pending_create,
            format_pending: snapshot.format_pending,
            format_pending_volume: snapshot.format_pending_volume.clone(),
            reported_root_id: snapshot.reported_root_id.clone(),
            owner: None,
        }
    }

    /// Returns the snapshot this journal records, without the schema marker or
    /// owner.
    #[must_use]
    pub fn into_snapshot(self) -> LedgerSnapshot {
        let Self {
            allocation,
            scope,
            entries,
            outcome_unknown,
            pending_create,
            format_pending,
            format_pending_volume,
            reported_root_id,
            ..
        } = self;
        LedgerSnapshot {
            allocation,
            scope,
            entries: entries.iter().map(LedgerEntry::from).collect(),
            outcome_unknown,
            pending_create,
            format_pending,
            format_pending_volume,
            reported_root_id,
        }
    }
}
