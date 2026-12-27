//! Model-checked transitions for generated ledger operations.

use proptest::prelude::*;

use super::{
    super::RecordingSink,
    Model,
    disposition,
    entries_from_mask,
    id,
    ops::{LedgerOp, OpKind},
    pending_kind,
    resource,
    snapshot_from_seed,
};
use crate::ownership::{ClearOutcome, PendingCreate, ResourceLedger};

/// Sets the recording sink's failure flag for the next operation.
fn set_failure(sink: &RecordingSink, fail: bool) { *sink.fail.lock().expect("fail flag") = fail; }

/// Finishes an unguarded durable transition after checking its result.
fn finish_durable(model: &mut Model, fail: bool, succeeded: bool) -> Result<(), TestCaseError> {
    prop_assert_eq!(
        succeeded,
        !fail,
        "an unguarded write reports the sink outcome"
    );
    if succeeded {
        model.accept_durable();
    }
    Ok(())
}

/// Finishes a tolerant transition, collecting a warning on failure.
fn finish_tolerant(model: &mut Model, fail: bool) {
    if fail {
        model.warnings += 1;
    } else {
        model.accept_durable();
    }
}

/// Guarded marker fields saved before a transition so failure can roll back.
struct GuardState {
    /// Pending-create marker.
    pending_create: Option<PendingCreate>,
    /// Format marker flag.
    format_pending: bool,
    /// Format marker volume.
    format_pending_volume: Option<String>,
    /// Uncertain attachment volume.
    attachment_uncertain: Option<String>,
}

/// Captures the guarded marker fields of `model`.
fn guard_state(model: &Model) -> GuardState {
    GuardState {
        pending_create: model.pending_create,
        format_pending: model.format_pending,
        format_pending_volume: model.format_pending_volume.clone(),
        attachment_uncertain: model.attachment_uncertain.clone(),
    }
}

/// Restores guarded marker fields saved before a failed transition.
fn restore_guard_state(model: &mut Model, state: GuardState) {
    model.pending_create = state.pending_create;
    model.format_pending = state.format_pending;
    model.format_pending_volume = state.format_pending_volume;
    model.attachment_uncertain = state.attachment_uncertain;
}

/// Runs a guarded transition, accepting durability on success and rolling back
/// the marker fields on failure.
fn apply_guard_change(
    model: &mut Model,
    fail: bool,
    change: impl FnOnce(&mut Model),
    action: impl FnOnce() -> bool,
) -> Result<(), TestCaseError> {
    let previous = guard_state(model);
    change(model);
    let succeeded = action();
    prop_assert_eq!(
        succeeded,
        !fail,
        "a guarded marker reports the sink outcome"
    );
    if succeeded {
        model.accept_durable();
    } else {
        restore_guard_state(model, previous);
    }
    Ok(())
}

/// Applies a record operation, durable or tolerant.
fn apply_record(
    ledger: &ResourceLedger,
    sink: &RecordingSink,
    model: &mut Model,
    op: LedgerOp,
) -> Result<(), TestCaseError> {
    set_failure(sink, op.fail);
    let chosen = disposition(op.disposition);
    model.upsert(resource(op.index), chosen);
    if op.kind == OpKind::RecordTolerant {
        ledger.record_tolerant(resource(op.index), chosen);
        finish_tolerant(model, op.fail);
        Ok(())
    } else {
        let succeeded = ledger.record(resource(op.index), chosen).is_ok();
        finish_durable(model, op.fail, succeeded)
    }
}

/// Applies an entry replacement, durable or tolerant.
fn apply_replace(
    ledger: &ResourceLedger,
    sink: &RecordingSink,
    model: &mut Model,
    op: LedgerOp,
) -> Result<(), TestCaseError> {
    set_failure(sink, op.fail);
    let entries = entries_from_mask(op.index & 0b1111, disposition(op.disposition));
    model.entries.clone_from(&entries);
    if op.kind == OpKind::ReplaceEntriesTolerant {
        ledger.replace_entries_tolerant(entries);
        finish_tolerant(model, op.fail);
        Ok(())
    } else {
        let succeeded = ledger.replace_entries(entries).is_ok();
        finish_durable(model, op.fail, succeeded)
    }
}

/// Applies a snapshot restore, durable or tolerant.
fn apply_restore(
    ledger: &ResourceLedger,
    sink: &RecordingSink,
    model: &mut Model,
    op: LedgerOp,
) -> Result<(), TestCaseError> {
    set_failure(sink, op.fail);
    let restored = snapshot_from_seed(op.seed, &model.allocation, &model.scope);
    model.restore(&restored);
    if op.kind == OpKind::RestoreSnapshotTolerant {
        ledger.restore_snapshot_tolerant(restored);
        finish_tolerant(model, op.fail);
        Ok(())
    } else {
        let succeeded = ledger.restore_snapshot(restored).is_ok();
        finish_durable(model, op.fail, succeeded)
    }
}

/// Applies a creation record with an optional reported root identifier.
fn apply_creation(
    ledger: &ResourceLedger,
    sink: &RecordingSink,
    model: &mut Model,
    op: LedgerOp,
) -> Result<(), TestCaseError> {
    set_failure(sink, op.fail);
    let chosen = disposition(op.disposition);
    model.upsert(resource(op.index), chosen);
    if model.reported_root_id.is_none() && op.seed & 1 != 0 {
        model.reported_root_id = Some(id(op.index));
    }
    let succeeded = ledger
        .record_creation_durable(
            vec![(resource(op.index), chosen)],
            model.reported_root_id.as_deref(),
        )
        .is_ok();
    finish_durable(model, op.fail, succeeded)
}

/// Applies an outcome or root flag transition.
fn apply_flag(
    ledger: &ResourceLedger,
    sink: &RecordingSink,
    model: &mut Model,
    op: LedgerOp,
) -> Result<(), TestCaseError> {
    set_failure(sink, op.fail);
    match op.kind {
        OpKind::MarkOutcomeUnknown => {
            model.outcome_unknown = true;
            let succeeded = ledger.mark_outcome_unknown().is_ok();
            finish_durable(model, op.fail, succeeded)
        }
        OpKind::MarkOutcomeUnknownTolerant => {
            model.outcome_unknown = true;
            ledger.mark_outcome_unknown_tolerant();
            finish_tolerant(model, op.fail);
            Ok(())
        }
        OpKind::ResolveOutcome => {
            model.outcome_unknown = false;
            let succeeded = ledger.resolve_outcome().is_ok();
            finish_durable(model, op.fail, succeeded)
        }
        OpKind::MarkRootUnproven => {
            model.root_unproven = true;
            let succeeded = ledger.mark_root_unproven().is_ok();
            finish_durable(model, op.fail, succeeded)
        }
        _ => Err(TestCaseError::fail(format!(
            "not a flag operation: {:?}",
            op.kind
        ))),
    }
}

/// Applies a guarded marker transition and restores the model on failure.
fn apply_guard(
    ledger: &ResourceLedger,
    sink: &RecordingSink,
    model: &mut Model,
    op: LedgerOp,
) -> Result<(), TestCaseError> {
    set_failure(sink, op.fail);
    match op.kind {
        OpKind::MarkPendingCreate => {
            let pending = pending_kind(op.disposition);
            apply_guard_change(
                model,
                op.fail,
                |state| state.pending_create = Some(pending),
                || ledger.mark_pending_create(pending).is_ok(),
            )
        }
        OpKind::ClearPendingCreate => apply_guard_change(
            model,
            op.fail,
            |state| state.pending_create = None,
            || ledger.clear_pending_create().is_ok(),
        ),
        OpKind::MarkFormatPending => {
            let volume_id = id(op.index);
            apply_guard_change(
                model,
                op.fail,
                |state| {
                    state.format_pending = true;
                    state.format_pending_volume = Some(volume_id.clone());
                },
                || ledger.mark_format_pending(&volume_id).is_ok(),
            )
        }
        OpKind::ClearFormatPending => apply_guard_change(
            model,
            op.fail,
            |state| {
                state.format_pending = false;
                state.format_pending_volume = None;
            },
            || ledger.clear_format_pending().is_ok(),
        ),
        OpKind::MarkAttachmentUncertain => {
            let volume_id = id(op.index);
            apply_guard_change(
                model,
                op.fail,
                |state| state.attachment_uncertain = Some(volume_id.clone()),
                || ledger.mark_attachment_uncertain(&volume_id).is_ok(),
            )
        }
        OpKind::ClearAttachmentUncertain => apply_guard_change(
            model,
            op.fail,
            |state| state.attachment_uncertain = None,
            || ledger.clear_attachment_uncertain().is_ok(),
        ),
        _ => Err(TestCaseError::fail(format!(
            "not a guarded marker operation: {:?}",
            op.kind
        ))),
    }
}

/// Applies one journal clear operation and checks its outcome.
fn apply_clear(
    ledger: &ResourceLedger,
    model: &mut Model,
    op: LedgerOp,
) -> Result<(), TestCaseError> {
    match op.kind {
        OpKind::ClearJournal => {
            let expected = if model.outcome_unknown {
                ClearOutcome::KeptUnknownOutcome
            } else {
                ClearOutcome::Cleared
            };
            let outcome = ledger
                .clear_journal()
                .expect("the recording sink clear succeeds");
            prop_assert_eq!(outcome, expected, "clear_journal outcome");
            if expected == ClearOutcome::Cleared {
                model.clears += 1;
            }
            Ok(())
        }
        _ => Err(TestCaseError::fail(format!(
            "not a clear operation: {:?}",
            op.kind
        ))),
    }
}

/// Applies one operation to the real ledger and updates the model.
pub(super) fn apply_operation(
    ledger: &ResourceLedger,
    sink: &RecordingSink,
    model: &mut Model,
    op: LedgerOp,
) -> Result<(), TestCaseError> {
    match op.kind {
        OpKind::Record | OpKind::RecordTolerant => apply_record(ledger, sink, model, op),
        OpKind::ReplaceEntries | OpKind::ReplaceEntriesTolerant => {
            apply_replace(ledger, sink, model, op)
        }
        OpKind::RestoreSnapshot | OpKind::RestoreSnapshotTolerant => {
            apply_restore(ledger, sink, model, op)
        }
        OpKind::RecordCreationDurable => apply_creation(ledger, sink, model, op),
        OpKind::MarkOutcomeUnknown
        | OpKind::MarkOutcomeUnknownTolerant
        | OpKind::ResolveOutcome
        | OpKind::MarkRootUnproven => apply_flag(ledger, sink, model, op),
        OpKind::MarkPendingCreate
        | OpKind::ClearPendingCreate
        | OpKind::MarkFormatPending
        | OpKind::ClearFormatPending
        | OpKind::MarkAttachmentUncertain
        | OpKind::ClearAttachmentUncertain => apply_guard(ledger, sink, model, op),
        OpKind::ClearJournal => apply_clear(ledger, model, op),
    }
}
