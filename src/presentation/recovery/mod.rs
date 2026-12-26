//! Operator-facing wording for `mriya recover`.
//!
//! The recovery engine reports typed cleanup results, ledger dispositions, and
//! settlement outcomes. This module turns those values into the lines the
//! command writes, and it is the only place the recovery path names the CLI
//! binary, the configuration key, or the cache-volume environment variable.

use std::fmt::Write as _;

use crate::{
    cleanup::CleanupReport,
    ownership::{AllocationTag, Disposition, ResourceLedger},
};

mod lines;
mod reasons;

pub use lines::{
    render_interrupted_while_replaying,
    render_journal_kept,
    render_no_journals,
    render_ownerless_diagnostic,
    render_pending_journals,
    render_pending_journals_notice,
    render_recovery_event,
    render_recovery_failed,
    render_recovery_warning,
    render_skipped_claim,
    render_skipped_live,
    render_stopped_before,
};
pub use reasons::{
    render_claim_failure,
    render_cleanup_unverified_reason,
    render_config_unreadable_reason,
    render_duplicate_unaccounted_address_resolution_reason,
    render_duplicate_unproven_root_resolution_reason,
    render_fence_failure,
    render_journal_open_failure,
    render_journal_read_failure,
    render_journal_removal_failed_reason,
    render_journal_repersist_failure,
    render_kept_reason,
    render_outcome_resolution_failed_reason,
    render_override_conflict,
    render_ownerless_keep_reason,
    render_promotion_warning,
    render_retention_unwritable_reason,
    render_unaccounted_address_resolution_failed_reason,
    render_unconfigured_reason,
    render_unknown_outcome_reason,
    render_unknown_outcome_resolution_failed_reason,
    render_unproven_root_resolution_failed_reason,
};

use super::init::{VOLUME_ENV_VAR, VOLUME_KEY};

/// Renders the resources one verified recovery removed or preserved.
///
/// Retained volumes carry the configuration hint because they become this
/// machine's cache; borrowed volumes are reported as detached, without a hint.
/// Every line ends with a newline.
///
/// # Parameters
///
/// - `tag`: allocation tag of the replayed journal.
/// - `report`: resources the verified cleanup removed or preserved.
/// - `ledger`: ownership dispositions recorded for the preserved resources.
///
/// # Returns
///
/// The report lines in the order the operator reads them.
///
/// # Examples
///
/// ```
/// use mriya::{
///     CleanupReport,
///     ownership::{AllocationScope, AllocationTag, Disposition, ResourceLedger, ResourceRef},
///     presentation::recovery::render_recovered,
/// };
///
/// let ledger = ResourceLedger::in_memory(AllocationScope::new("fr-par-1", "project"));
/// ledger
///     .record(
///         ResourceRef::instance_volume("vol-1", "fr-par-1"),
///         Disposition::Retained,
///     )
///     .expect("the in-memory ledger records the volume");
/// let mut report = CleanupReport::default();
/// report
///     .preserved
///     .push(ResourceRef::instance_volume("vol-1", "fr-par-1"));
/// let tag = AllocationTag::parse("mriya-alloc-output").expect("the tag parses");
///
/// assert!(
///     render_recovered(&tag, &report, &ledger)
///         .contains("configure it with default_volume_id = \"vol-1\""),
/// );
/// ```
#[must_use]
pub fn render_recovered(
    tag: &AllocationTag,
    report: &CleanupReport,
    ledger: &ResourceLedger,
) -> String {
    let mut rendered = String::new();
    writeln!(rendered, "recovered {tag}").ok();
    for resource in &report.removed {
        writeln!(rendered, "  removed {resource}").ok();
    }
    for resource in &report.preserved {
        match ledger
            .find(resource.kind(), resource.id())
            .map(|entry| entry.disposition)
        {
            Some(Disposition::Retained) => {
                writeln!(
                    rendered,
                    "  retained {resource}; configure it with {VOLUME_KEY} = \"{id}\" or \
                     {VOLUME_ENV_VAR}={id}",
                    id = resource.id()
                )
                .ok();
            }
            Some(Disposition::Borrowed) => {
                writeln!(
                    rendered,
                    "  detached {resource}; it is borrowed, so it is not configured here"
                )
                .ok();
            }
            Some(Disposition::Owned) | None => {
                writeln!(rendered, "  preserved {resource}").ok();
            }
        }
    }
    for warning in &report.warnings {
        writeln!(rendered, "  warning: {warning}").ok();
    }
    rendered
}

/// Renders the kept-journal hint for retained volumes missing from
/// configuration.
///
/// Returns an empty string when no volume is missing. Every line ends with a
/// newline.
///
/// # Parameters
///
/// - `unconfigured`: retained volume identifiers not recorded in configuration.
///
/// # Returns
///
/// One hint line per unconfigured volume.
#[must_use]
pub fn render_unconfigured_volumes(unconfigured: &[String]) -> String {
    let mut rendered = String::new();
    for volume_id in unconfigured {
        writeln!(
            rendered,
            "  the journal is kept until {volume_id} is recorded in configuration"
        )
        .ok();
    }
    rendered
}

#[cfg(test)]
mod tests {
    //! Rendering tests for the recovery report and settlement hint.

    use rstest::rstest;

    use super::{render_recovered, render_unconfigured_volumes};
    use crate::{
        cleanup::CleanupReport,
        ownership::{AllocationScope, AllocationTag, Disposition, ResourceLedger, ResourceRef},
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

        let rendered = render_recovered(&tag, &report, &ledger);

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
    fn the_settlement_hint_names_only_the_volumes_that_keep_the_journal() {
        let rendered = render_unconfigured_volumes(&[String::from("vol-cache")]);
        assert!(
            rendered.contains("the journal is kept until vol-cache is recorded in configuration"),
            "{rendered}"
        );
        assert!(
            render_unconfigured_volumes(&[]).is_empty(),
            "no unconfigured volume needs no configuration hint"
        );
    }
}
