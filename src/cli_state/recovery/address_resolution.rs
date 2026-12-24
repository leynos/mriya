//! Operator-supplied resolution of journals whose create response reported an
//! unaccounted public address.
//!
//! A journal carrying the public-address guard blocks server deletion until an
//! operator supplies verified evidence. This module owns the two explicit,
//! tag-addressed inputs: a public address identifier the operator verified as
//! owned and dynamic, or an assertion that the unaccounted addresses and their
//! server were removed. It never infers ownership from a later server
//! attachment map, because the guard exists precisely when an address could
//! not be matched to the create response.

use mriya::{
    AllocationTag,
    ResourceLedger,
    presentation::recovery::{
        render_duplicate_unaccounted_address_resolution_reason,
        render_unaccounted_address_resolution_failed_reason,
    },
};

use crate::cli::UnaccountedAddressResolution;

/// Rejects more than one resolution for the same allocation tag.
///
/// Each journal has one guard for the addresses a single create response
/// reported, so two values for the same tag are contradictory. Failing before
/// any journal is opened avoids applying the first value speculatively.
///
/// # Errors
///
/// Returns the rendered reason naming the duplicated tag.
pub(super) fn validate_unique(
    resolutions: &[(AllocationTag, UnaccountedAddressResolution)],
) -> Result<(), String> {
    let mut seen: Vec<&AllocationTag> = Vec::new();
    for (tag, _) in resolutions {
        if seen.contains(&tag) {
            return Err(render_duplicate_unaccounted_address_resolution_reason(
                tag.as_str(),
            ));
        }
        seen.push(tag);
    }
    Ok(())
}

/// Applies one resolution to the open ledger.
fn apply_resolution(
    resolution: &UnaccountedAddressResolution,
    ledger: &ResourceLedger,
) -> Result<(), String> {
    let result = match resolution {
        UnaccountedAddressResolution::AddressId(address_id) => {
            ledger.resolve_unaccounted_public_address(address_id)
        }
        UnaccountedAddressResolution::Removed => {
            ledger.settle_unaccounted_public_addresses_removed()
        }
    };
    result.map_err(|error| render_unaccounted_address_resolution_failed_reason(&error.message))
}

/// Applies the operator's resolution when `ledger` carries the address guard.
///
/// A journal without the guard is left untouched, so rerunning the same
/// command after a partial replay is harmless. A supplied resolution that
/// cannot be persisted returns a rendered reason so recovery keeps the journal
/// and runs no cleanup.
///
/// # Errors
///
/// Returns a rendered reason when the matching resolution cannot be recorded.
pub(super) fn apply_address_matching(
    tag: &AllocationTag,
    ledger: &ResourceLedger,
    resolutions: &[(AllocationTag, UnaccountedAddressResolution)],
) -> Result<(), String> {
    if !ledger.has_unaccounted_public_addresses() {
        return Ok(());
    }
    let Some((_, resolution)) = resolutions.iter().find(|(candidate, _)| candidate == tag) else {
        return Ok(());
    };
    apply_resolution(resolution, ledger)
}
