//! Rendering tests for the resource report and the settlement status.

use mriya::{
    AllocationScope,
    AllocationTag,
    CleanupReport,
    Disposition,
    ResourceLedger,
    ResourceRef,
};
use rstest::rstest;

use super::super::{
    report::{report_recovered, report_settlement},
    settlement::{KeptReason, Settlement},
};

#[rstest]
#[case::retained(Disposition::Retained, true)]
#[case::borrowed(Disposition::Borrowed, false)]
fn the_resource_report_uses_the_recorded_disposition(
    #[case] disposition: Disposition,
    #[case] expects_configuration_hint: bool,
) {
    let ledger = ResourceLedger::in_memory(AllocationScope::new("fr-par-1", "project"));
    ledger
        .record(
            ResourceRef::instance_volume("vol-1", "fr-par-1"),
            disposition,
        )
        .expect("the in-memory ledger records the volume");
    let mut report = CleanupReport::default();
    report
        .preserved
        .push(ResourceRef::instance_volume("vol-1", "fr-par-1"));
    let tag = AllocationTag::parse("mriya-alloc-output").expect("the tag must parse");
    let mut output = Vec::new();

    report_recovered(&mut output, &tag, &report, &ledger);

    let rendered = String::from_utf8(output).expect("the report must be UTF-8");
    assert!(
        rendered.contains("SCW_DEFAULT_VOLUME_ID=vol-1") == expects_configuration_hint,
        "the configuration hint must follow the disposition: {rendered}"
    );
    if !expects_configuration_hint {
        assert!(
            rendered.contains("detached"),
            "a borrowed volume must be reported as detached: {rendered}"
        );
        assert!(
            !rendered.contains("retained"),
            "a borrowed volume must not be reported as retained: {rendered}"
        );
    }
}

#[test]
fn the_settlement_report_names_only_the_volumes_that_keep_the_journal() {
    let mut output = Vec::new();

    report_settlement(
        &mut output,
        &Settlement::kept_unconfigured(vec![String::from("vol-cache")]),
    );

    let rendered = String::from_utf8(output).expect("the report must be UTF-8");
    assert!(
        rendered.contains("the journal is kept until vol-cache is recorded in configuration"),
        "{rendered}"
    );

    let mut settled_output = Vec::new();
    report_settlement(&mut settled_output, &Settlement::Settled);
    assert!(
        settled_output.is_empty(),
        "a settled journal needs no configuration hint"
    );
}

/// A kept journal that is not an unconfigured retained volume prints no
/// per-volume configuration hint.
#[rstest]
#[case::unknown(KeptReason::UnknownOutcome, "an allocation outcome is unknown")]
#[case::unreadable(KeptReason::ConfigurationUnreadable, "could not be read")]
#[case::unwritable(KeptReason::RetentionUnwritable, "retention could not be written")]
fn other_kept_reasons_print_no_configuration_hint(#[case] kind: KeptReason, #[case] reason: &str) {
    let mut output = Vec::new();

    report_settlement(&mut output, &Settlement::kept(String::from(reason), kind));

    let rendered = String::from_utf8(output).expect("the report must be UTF-8");
    assert!(
        rendered.is_empty(),
        "only an unconfigured retained volume prints the hint: {rendered}"
    );
}
