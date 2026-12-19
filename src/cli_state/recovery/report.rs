//! Rendering of a verified recovery.
//!
//! The resource report and the journal status are separate: resources are
//! described from the cleanup report and the ledger's dispositions, while the
//! journal status is rendered from the settlement's typed reason. A borrowed
//! volume is detached by cleanup but belongs to someone else, so it is never
//! presented as a cache the operator should configure.
//!
//! The configuration key and environment variable names live here, in the
//! adapter, rather than in the domain disposition: what to configure is an
//! operator-facing instruction, not part of what a disposition means.

use std::io::Write;

use mriya::{AllocationTag, CleanupReport, Disposition, ResourceLedger};

use super::settlement::{KeptReason, Settlement};

/// Configuration key that holds the cache volume identifier.
const VOLUME_KEY: &str = "default_volume_id";
/// Environment variable that overrides the cache volume identifier.
const VOLUME_ENV_VAR: &str = "SCW_DEFAULT_VOLUME_ID";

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
                    "  retained {resource}; configure it with {VOLUME_KEY} = \"{id}\" or \
                     {VOLUME_ENV_VAR}={id}",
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
/// Only a kept settlement for an unconfigured retained volume prints the
/// per-volume hint; cleanup failures and unknown outcomes are reported by the
/// caller with their own reasons.
pub(super) fn report_settlement(stdout: &mut impl Write, settlement: &Settlement) {
    let Settlement::Kept { unconfigured, .. } = settlement else {
        return;
    };
    if !matches!(
        settlement.kept_reason(),
        Some(KeptReason::UnconfiguredRetainedVolume)
    ) {
        return;
    }
    for volume_id in unconfigured {
        writeln!(
            stdout,
            "  the journal is kept until {volume_id} is recorded in configuration"
        )
        .ok();
    }
}
