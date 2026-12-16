//! Unit tests for the journal-clearance notes and the typed recovery reasons.

use super::*;
use crate::{
    init::retain::tests::ledger_with_journal,
    ownership::{Disposition, JournalRef, ResourceKind, ResourceRef},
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
    assert!(
        warnings.iter().any(|warning| warning.contains("kept")),
        "the note must say the journal was kept: {warnings:?}"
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
        warnings
            .iter()
            .any(|warning| warning.contains("vol-1") && warning.contains("not configured")),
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

    assert!(
        journal_residue_note(&ledger, None).is_empty(),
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

    let note = journal_residue_note(&ledger, None);

    assert!(note.contains("unknown"), "{note}");
    assert!(note.contains("journal"), "{note}");
}

/// An interrupted cleanup names the retained volume so the operator can
/// configure it before replaying the journal.
#[test]
fn an_interrupted_cleanup_names_the_retained_volume() {
    let (_temp, ledger) = ledger_with_journal();

    let note = interrupted_note(&ledger, Some("vol-1"));

    for expected in [
        "interrupted",
        "vol-1",
        VOLUME_KEY,
        VOLUME_ENV_VAR,
        "mriya recover",
        "journal",
    ] {
        assert!(
            note.contains(expected),
            "`{expected}` must appear in: {note}"
        );
    }

    let without_volume = interrupted_note(&ledger, None);
    assert!(
        !without_volume.contains(VOLUME_KEY),
        "no volume instruction belongs in an allocation-free message: {without_volume}"
    );
}

/// The typed reason itself carries no CLI sentence: the renderer owns the
/// wording, and the same value renders the same operator text.
#[test]
fn a_typed_recovery_reason_renders_into_the_operator_note() {
    let reason = InitRecovery::CleanupInterrupted {
        retained_volume: Some(String::from("vol-1")),
        journal: JournalRef::parse("runs/a.json"),
    };

    let rendered = render_init_recovery(&reason);

    assert!(rendered.contains("vol-1"), "{rendered}");
    assert!(rendered.contains("mriya recover"), "{rendered}");
    assert!(rendered.contains("runs/a.json"), "{rendered}");
}

/// A retained volume formatted successfully names the configuration key and
/// the recovery step through the renderer, not through a stored sentence.
#[test]
fn a_retained_formatted_volume_renders_its_instructions() {
    let rendered = render_init_recovery(&InitRecovery::RetainedFormatted {
        volume_id: String::from("vol-1"),
    });

    for expected in ["vol-1", VOLUME_KEY, VOLUME_ENV_VAR, "mriya recover"] {
        assert!(rendered.contains(expected), "{rendered}");
    }
}
