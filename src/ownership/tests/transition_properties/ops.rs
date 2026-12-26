//! Generated operations for the ledger transition property.

use proptest::prelude::*;

use super::{disposition_selector, index};

/// The ledger operation a generated step runs.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum OpKind {
    /// Durable single-resource record.
    Record,
    /// Tolerant single-resource record.
    RecordTolerant,
    /// Durable entry replacement.
    ReplaceEntries,
    /// Tolerant entry replacement.
    ReplaceEntriesTolerant,
    /// Durable snapshot restore.
    RestoreSnapshot,
    /// Tolerant snapshot restore.
    RestoreSnapshotTolerant,
    /// Durable creation record with an optional reported root.
    RecordCreationDurable,
    /// Durable unknown-outcome mark.
    MarkOutcomeUnknown,
    /// Tolerant unknown-outcome mark.
    MarkOutcomeUnknownTolerant,
    /// Durable unknown-outcome resolution.
    ResolveOutcome,
    /// Durable unproven-root mark.
    MarkRootUnproven,
    /// Guarded pending-create mark.
    MarkPendingCreate,
    /// Guarded pending-create clear.
    ClearPendingCreate,
    /// Guarded format-pending mark.
    MarkFormatPending,
    /// Guarded format-pending clear.
    ClearFormatPending,
    /// Guarded attachment-uncertain mark.
    MarkAttachmentUncertain,
    /// Guarded attachment-uncertain clear.
    ClearAttachmentUncertain,
    /// Journal clear after verified cleanup.
    ClearJournal,
}

/// Generates one operation kind.
fn op_kind() -> impl Strategy<Value = OpKind> {
    prop_oneof![
        Just(OpKind::Record),
        Just(OpKind::RecordTolerant),
        Just(OpKind::ReplaceEntries),
        Just(OpKind::ReplaceEntriesTolerant),
        Just(OpKind::RestoreSnapshot),
        Just(OpKind::RestoreSnapshotTolerant),
        Just(OpKind::RecordCreationDurable),
        Just(OpKind::MarkOutcomeUnknown),
        Just(OpKind::MarkOutcomeUnknownTolerant),
        Just(OpKind::ResolveOutcome),
        Just(OpKind::MarkRootUnproven),
        Just(OpKind::MarkPendingCreate),
        Just(OpKind::ClearPendingCreate),
        Just(OpKind::MarkFormatPending),
        Just(OpKind::ClearFormatPending),
        Just(OpKind::MarkAttachmentUncertain),
        Just(OpKind::ClearAttachmentUncertain),
        Just(OpKind::ClearJournal),
    ]
}

/// One generated ledger operation and the sink outcome it requests.
#[derive(Clone, Copy, Debug)]
pub(super) struct LedgerOp {
    /// Operation to run.
    pub(super) kind: OpKind,
    /// Resource or mask selector.
    pub(super) index: u8,
    /// Disposition or pending selector.
    pub(super) disposition: u8,
    /// Whether the sink fails this write.
    pub(super) fail: bool,
    /// Seed for optional identifiers and restored snapshots.
    pub(super) seed: u32,
}

/// Generates one ledger operation.
pub(super) fn ledger_op() -> impl Strategy<Value = LedgerOp> {
    (
        op_kind(),
        index(),
        disposition_selector(),
        any::<bool>(),
        any::<u32>(),
    )
        .prop_map(|(kind, index, disposition, fail, seed)| LedgerOp {
            kind,
            index,
            disposition,
            fail,
            seed,
        })
}
