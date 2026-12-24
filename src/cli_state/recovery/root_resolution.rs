//! Operator-supplied resolution of journals whose create-time root is unproven.
//!
//! A journal carrying the unproven-root marker blocks server deletion until an
//! operator supplies verified evidence. This module owns the two explicit,
//! tag-addressed inputs: a root volume identifier the operator verified, or an
//! assertion that the unproven root and its server were removed. It never
//! inspects the server's attachment map, because a replacement volume in slot
//! zero is not evidence of which volume the create reported.

use mriya::{
    AllocationTag,
    ResourceLedger,
    presentation::recovery::{
        render_duplicate_unproven_root_resolution_reason,
        render_unproven_root_resolution_failed_reason,
    },
};

use crate::cli::UnprovenRootResolution;

/// Rejects more than one resolution for the same allocation tag.
///
/// Each journal has one create-time root, so two values for the same tag are
/// contradictory. Failing before any journal is opened avoids applying the
/// first value speculatively.
///
/// # Errors
///
/// Returns the rendered reason naming the duplicated tag.
pub(super) fn validate_unique(
    resolutions: &[(AllocationTag, UnprovenRootResolution)],
) -> Result<(), String> {
    let mut seen: Vec<&AllocationTag> = Vec::new();
    for (tag, _) in resolutions {
        if seen.contains(&tag) {
            return Err(render_duplicate_unproven_root_resolution_reason(
                tag.as_str(),
            ));
        }
        seen.push(tag);
    }
    Ok(())
}

/// Applies one resolution to the open ledger.
fn apply_resolution(
    resolution: &UnprovenRootResolution,
    ledger: &ResourceLedger,
) -> Result<(), String> {
    let result = match resolution {
        UnprovenRootResolution::RootId(root_id) => ledger.resolve_unproven_root(root_id),
        UnprovenRootResolution::Removed => ledger.settle_unproven_root_removed(),
    };
    result.map_err(|error| render_unproven_root_resolution_failed_reason(&error.message))
}

/// Applies the operator's resolution when `ledger` has an unproven root.
///
/// A journal without the marker is left untouched, so rerunning the same
/// command after a partial replay is harmless. A supplied resolution that
/// cannot be persisted returns a rendered reason so recovery keeps the
/// journal and runs no cleanup.
///
/// # Errors
///
/// Returns a rendered reason when the matching resolution cannot be recorded.
pub(super) fn apply_matching(
    tag: &AllocationTag,
    ledger: &ResourceLedger,
    resolutions: &[(AllocationTag, UnprovenRootResolution)],
) -> Result<(), String> {
    if !ledger.has_unproven_root() {
        return Ok(());
    }
    let Some((_, resolution)) = resolutions.iter().find(|(candidate, _)| candidate == tag) else {
        return Ok(());
    };
    apply_resolution(resolution, ledger)
}
