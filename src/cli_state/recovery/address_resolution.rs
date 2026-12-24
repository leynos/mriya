//! Operator-supplied resolution of journals whose create response reported an
//! unaccounted public address.
//!
//! A journal carrying the public-address guard blocks server deletion until an
//! operator supplies verified evidence for every recorded unaccounted address.
//! This module owns the two explicit, tag-addressed inputs: a public address
//! identifier the operator verified as owned and dynamic, repeated once per
//! address, or a single assertion that all the unaccounted addresses and their
//! server were removed. A journal whose number of unaccounted addresses is
//! unknown, such as one written before per-address entries were recorded,
//! cannot be cleared by identifiers and needs the removal assertion. It never
//! infers ownership from a later server attachment map, because the guard
//! exists precisely when an address could not be matched to the create
//! response.

use mriya::{
    AllocationTag,
    ResourceLedger,
    presentation::recovery::{
        render_duplicate_unaccounted_address_resolution_reason,
        render_unaccounted_address_resolution_failed_reason,
    },
};

use crate::cli::UnaccountedAddressResolution;

/// Rejects resolves for one tag that cannot all apply.
///
/// Several identifiers for the same tag are valid: a create response can
/// report more than one address that could not be accounted for, and each
/// verified identifier resolves one of them. A confirmed removal for a tag is
/// instead a statement about every address in that journal, so combining it
/// with an identifier for the same tag, or repeating it, is contradictory.
/// Failing before any journal is opened avoids applying earlier values
/// speculatively.
///
/// # Errors
///
/// Returns the rendered reason naming the tag whose resolutions conflict.
pub(super) fn validate_unique(
    resolutions: &[(AllocationTag, UnaccountedAddressResolution)],
) -> Result<(), String> {
    for (tag, resolution) in resolutions {
        if matches!(resolution, UnaccountedAddressResolution::Removed) {
            let count = resolutions
                .iter()
                .filter(|(candidate, _)| candidate == tag)
                .count();
            if count > 1 {
                return Err(render_duplicate_unaccounted_address_resolution_reason(
                    tag.as_str(),
                ));
            }
        }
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
    for (candidate, resolution) in resolutions {
        if candidate != tag {
            continue;
        }
        apply_resolution(resolution, ledger)?;
        if !ledger.has_unaccounted_public_addresses() {
            break;
        }
    }
    Ok(())
}
