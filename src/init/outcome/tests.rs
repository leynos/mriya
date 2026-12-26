//! Unit tests for the journal-clearance notes and the typed recovery reasons.

use super::*;
use crate::{
    init::retain::tests::ledger_with_journal,
    ownership::{Disposition, ResourceKind, ResourceRef},
};

/// Records `vol-1` as owned, promoting it to retained when asked.
fn record_volume(ledger: &ResourceLedger, is_retained: bool) {
    ledger
        .record(
            ResourceRef::instance_volume("vol-1", "fr-par-1"),
            Disposition::Owned,
        )
        .expect("the journal accepts the record");
    if is_retained {
        ledger
            .promote(ResourceKind::InstanceVolume, "vol-1", Disposition::Retained)
            .expect("the recorded volume can be promoted");
    }
}

#[test]
fn an_unknown_outcome_keeps_and_names_the_journal() {
    let (_temp, ledger) = ledger_with_journal();
    ledger
        .mark_outcome_unknown()
        .expect("the journal accepts the unknown outcome");
    let mut warnings = Vec::new();

    let kept = clear_journal(&ledger, None, &mut warnings);

    assert!(matches!(kept, Some(InitRecovery::OutcomeUnknownKept)));
    assert_eq!(
        warnings,
        vec![InitWarning::Recovery(InitRecovery::OutcomeUnknownKept)],
        "the note must record that the journal was kept"
    );
}

#[test]
fn a_settled_outcome_removes_the_journal_without_a_note() {
    let (_temp, ledger) = ledger_with_journal();
    let mut warnings = Vec::new();

    let kept = clear_journal(&ledger, None, &mut warnings);

    assert_eq!(kept, None);
    assert!(warnings.is_empty(), "{warnings:?}");
}

/// A retained volume configuration does not name is the journal's only
/// durable pointer, so the journal stays until the volume is configured.
#[test]
fn a_retained_volume_keeps_the_journal_until_it_is_configured() {
    let (_temp, ledger) = ledger_with_journal();
    record_volume(&ledger, true);
    let mut warnings = Vec::new();

    let kept = clear_journal(&ledger, None, &mut warnings);

    assert!(
        matches!(
            kept,
            Some(InitRecovery::RetainedUnconfigured { ref volume_ids, .. })
                if volume_ids.as_slice() == ["vol-1"]
        ),
        "{kept:?}"
    );
    assert!(
        matches!(
            warnings.as_slice(),
            [InitWarning::Recovery(InitRecovery::RetainedUnconfigured {
                volume_ids,
                journal: None,
            })] if volume_ids.as_slice() == ["vol-1"]
        ),
        "the note must name the unconfigured volume: {warnings:?}"
    );
    assert!(
        ledger
            .journal_path()
            .is_some_and(|reference| camino::Utf8Path::new(reference.as_str()).exists()),
        "the journal must remain on disk while the volume is unconfigured"
    );

    let mut configured_warnings = Vec::new();
    let cleared = clear_journal(&ledger, Some("vol-1"), &mut configured_warnings);

    assert_eq!(
        cleared, None,
        "a configured volume no longer keeps the journal"
    );
    assert!(configured_warnings.is_empty(), "{configured_warnings:?}");
}

/// A never-formatted volume cleanup deleted leaves no retained entry, so
/// its journal can be removed as before.
#[test]
fn a_verified_deletion_removes_the_journal() {
    let (_temp, ledger) = ledger_with_journal();
    record_volume(&ledger, false);

    assert_eq!(
        journal_residue(&ledger, None),
        None,
        "a verified deletion leaves no residue"
    );

    let mut warnings = Vec::new();
    let kept = clear_journal(&ledger, None, &mut warnings);

    assert_eq!(kept, None);
    assert!(warnings.is_empty(), "{warnings:?}");
}

/// The journal note for later operators names the volume and the journal.
#[test]
fn an_unknown_outcome_residue_names_the_journal() {
    let (_temp, ledger) = ledger_with_journal();
    ledger
        .mark_outcome_unknown()
        .expect("the journal accepts the unknown outcome");

    let residue = journal_residue(&ledger, None);

    assert!(
        matches!(
            residue,
            Some(InitRecovery::OutcomeUnknownResidue { journal: Some(_) })
        ),
        "{residue:?}"
    );
}

/// An interrupted cleanup names the retained volume so the operator can
/// configure it before replaying the journal.
#[test]
fn an_interrupted_cleanup_names_the_retained_volume() {
    let (_temp, ledger) = ledger_with_journal();

    let reason = interrupted_recovery(&ledger, Some("vol-1"));

    assert!(
        matches!(
            reason,
            InitRecovery::CleanupInterrupted {
                retained_volume: Some(ref volume_id),
                journal: Some(_),
            } if volume_id == "vol-1"
        ),
        "{reason:?}"
    );

    let without_volume = interrupted_recovery(&ledger, None);
    assert!(
        matches!(
            without_volume,
            InitRecovery::CleanupInterrupted {
                retained_volume: None,
                journal: Some(_),
            }
        ),
        "no volume instruction belongs in an allocation-free reason: {without_volume:?}"
    );
}
