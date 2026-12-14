//! Rendering of a verified recovery.
//!
//! The resource report and the journal status are separate: resources are
//! described from the cleanup report and the ledger's dispositions, while the
//! journal status is rendered from the settlement result. A borrowed volume is
//! detached by cleanup but belongs to someone else, so it is never presented
//! as a cache the operator should configure.

use std::io::Write;

use mriya::{AllocationTag, CleanupReport, Disposition, ResourceLedger};

use super::settlement::Settlement;

/// Prints the resources one verified recovery removed or preserved.
///
/// Retained volumes carry the configuration hint because they become this
/// machine's cache; borrowed volumes are reported as detached, without a hint.
pub(super) fn report_recovered(
    stdout: &mut impl Write,
    tag: &AllocationTag,
    report: &CleanupReport,
    ledger: &ResourceLedger,
) {
    writeln!(stdout, "recovered {tag}").ok();
    for resource in &report.removed {
        writeln!(stdout, "  removed {resource}").ok();
    }
    for resource in &report.preserved {
        match ledger
            .find(resource.kind(), resource.id())
            .map(|entry| entry.disposition)
        {
            Some(Disposition::Retained) => {
                writeln!(
                    stdout,
                    "  retained {resource}; configure it with default_volume_id = \"{id}\" \
                     or SCW_DEFAULT_VOLUME_ID={id}",
                    id = resource.id()
                )
                .ok();
            }
            Some(Disposition::Borrowed) => {
                writeln!(
                    stdout,
                    "  detached {resource}; it is borrowed, so it is not configured here"
                )
                .ok();
            }
            Some(Disposition::Owned) | None => {
                writeln!(stdout, "  preserved {resource}").ok();
            }
        }
    }
    for warning in &report.warnings {
        writeln!(stdout, "  warning: {warning}").ok();
    }
}

/// Prints the journal's status from the settlement result.
///
/// Only a settlement that kept the journal for an unconfigured retained
/// volume prints the per-volume hint; cleanup failures and unknown outcomes
/// are reported by the caller with their own reasons.
pub(super) fn report_settlement(stdout: &mut impl Write, settlement: &Settlement) {
    if let Settlement::Kept { unconfigured, .. } = settlement {
        for volume_id in unconfigured {
            writeln!(
                stdout,
                "  the journal is kept until {volume_id} is recorded in configuration"
            )
            .ok();
        }
    }
}
