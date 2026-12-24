//! The on-disk journal schema and its translation to the ownership domain.
//!
//! The ownership module holds the ledger's in-memory types and knows nothing
//! about JSON. This module owns the whole persistence format: every type the
//! journal file contains is defined here or in [`leaves`], with the field
//! names, defaults and string encodings that earlier builds wrote, and converts
//! explicitly to and from the domain types. The domain types carry no `serde`
//! derives or attributes, so changing one cannot silently change the on-disk
//! format.
//!
//! [`ProcessIdentity`] is the one exception: its owner record is defined by the
//! recovery module and is shared with the claim file, whose format the same
//! module owns.

mod leaves;

pub use leaves::{
    JournalAllocationTag,
    JournalDisposition,
    JournalPendingCreate,
    JournalResourceKind,
    JournalResourceRef,
    JournalScope,
    JournalStorageFamily,
    JournalUnaccountedAddress,
};
use serde::{Deserialize, Serialize};

use crate::{
    ownership::{
        LedgerEntry,
        LedgerSnapshot,
        PendingCreate,
        ResourceRef,
        UnaccountedPublicAddress,
    },
    recovery::ProcessIdentity,
};

/// One resource recorded in a journal file.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct JournalEntry {
    /// The resource itself.
    pub resource: JournalResourceRef,
    /// How mriya came to hold it.
    pub disposition: JournalDisposition,
}

impl From<&LedgerEntry> for JournalEntry {
    fn from(entry: &LedgerEntry) -> Self {
        Self {
            resource: JournalResourceRef::from(entry.resource.clone()),
            disposition: entry.disposition.into(),
        }
    }
}

impl From<&JournalEntry> for LedgerEntry {
    fn from(entry: &JournalEntry) -> Self {
        Self::new(
            ResourceRef::from(entry.resource.clone()),
            entry.disposition.into(),
        )
    }
}

/// Contents of one journal file.
///
/// The field names, the `serde(default)` behaviour, and the omission rules are
/// the on-disk contract: a journal written by an earlier build decodes into
/// this type, and a rewritten journal keeps the same bytes for the same
/// snapshot. Do not reorder or rename a field without a schema version bump.
#[expect(
    clippy::struct_excessive_bools,
    reason = "each uncertainty flag is an independent journal field"
)]
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct JournalRecord {
    /// Schema version of this record.
    pub version: u32,
    /// Correlation tag shared by the recorded resources.
    pub allocation: JournalAllocationTag,
    /// Zone and project that bound the records.
    pub scope: JournalScope,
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
    pub pending_create: Option<JournalPendingCreate>,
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
    /// Cache volume whose attachment request may still commit.
    ///
    /// Present while a timed-out or failed attachment could still apply;
    /// cleanup and recovery refuse to delete the server until it is resolved.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attachment_uncertain: Option<String>,
    /// Whether a recovered create response left its create-time root unproven.
    ///
    /// Present while cleanup and recovery must keep an owned server
    /// undeleted because the route to its unrecorded root is the only way to
    /// find it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub root_unproven: bool,
    /// Whether a create response reported a public address that could not be
    /// accounted for or whose allocation type could not be verified.
    ///
    /// Present while cleanup and recovery must keep an owned server undeleted
    /// because deleting it could lose the only route to an unrecorded address.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub public_addresses_unaccounted: bool,
    /// Every public address the create response reported that could not be
    /// accounted for.
    ///
    /// Absent in journals written before the field existed; those carry only
    /// [`JournalRecord::public_addresses_unaccounted`].
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub unaccounted_public_addresses: Vec<JournalUnaccountedAddress>,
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
            allocation: snapshot.allocation.clone().into(),
            scope: snapshot.scope.clone().into(),
            entries: snapshot.entries.iter().map(JournalEntry::from).collect(),
            outcome_unknown: snapshot.outcome_unknown,
            pending_create: snapshot.pending_create.map(JournalPendingCreate::from),
            format_pending: snapshot.format_pending,
            format_pending_volume: snapshot.format_pending_volume.clone(),
            reported_root_id: snapshot.reported_root_id.clone(),
            attachment_uncertain: snapshot.attachment_uncertain.clone(),
            root_unproven: snapshot.root_unproven,
            public_addresses_unaccounted: snapshot.public_addresses_unaccounted,
            unaccounted_public_addresses: snapshot
                .unaccounted_public_addresses
                .iter()
                .cloned()
                .map(JournalUnaccountedAddress::from)
                .collect(),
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
            attachment_uncertain,
            root_unproven,
            public_addresses_unaccounted,
            unaccounted_public_addresses,
            ..
        } = self;
        LedgerSnapshot {
            allocation: allocation.into(),
            scope: scope.into(),
            entries: entries.iter().map(LedgerEntry::from).collect(),
            outcome_unknown,
            pending_create: pending_create.map(PendingCreate::from),
            format_pending,
            format_pending_volume,
            reported_root_id,
            attachment_uncertain,
            root_unproven,
            public_addresses_unaccounted,
            unaccounted_public_addresses: unaccounted_public_addresses
                .into_iter()
                .map(UnaccountedPublicAddress::from)
                .collect(),
        }
    }
}
