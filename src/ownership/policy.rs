//! Provider-neutral ownership policy for resources a run did not record.
//!
//! Cleanup reads a refreshed server and finds resources the ledger never
//! recorded. Deciding whether those belong to the run is a policy question
//! about how the run allocated, not a fact about the provider's API, so the
//! rules live here. An adapter reduces its provider response to the facts these
//! functions take — the attachment index, the dynamic flag, and whether the
//! resource was created with the run's server — and translates the returned
//! [`Disposition`] back into its own vocabulary.
//!
//! The rules are deliberately conservative. A resource recorded as owned is
//! deleted by cleanup, so an unrecorded resource is only owned when the run's
//! own allocation provably created it.

use crate::ownership::Disposition;

/// Which slot an attachment occupies on a server.
///
/// The role is a provider-neutral fact: an adapter maps its own index or
/// ordering onto it, and the policy decides what that role means for
/// ownership.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum VolumeRole {
    /// The root volume, created with the server itself.
    AllocationRoot,
    /// Any other attachment, which may have been added after the run read the
    /// server.
    Additional,
}

/// Decides the disposition of a volume the ledger never recorded.
///
/// A root volume created with the server is the run's own allocation, so
/// cleanup owns it and may delete it: a journal that lost the root entry — for
/// example a crash between recording the server and its root — still cleans it
/// up. Any other unrecorded volume may have been attached by the user after
/// mriya read the server, so it is borrowed and only ever detached.
///
/// # Parameters
///
/// - `role`: which slot the volume occupies on the server.
/// - `is_root_of_allocation`: whether the provider's create response for this run reported the
///   volume as the server's root. Ignored for [`VolumeRole::Additional`], because an additional
///   attachment is never the allocation's root.
///
/// # Returns
///
/// [`Disposition::Owned`] for an allocation root, and
/// [`Disposition::Borrowed`] otherwise.
///
/// # Examples
///
/// ```
/// use mriya::ownership::{VolumeRole, classify_unrecorded_volume};
///
/// assert_eq!(
///     classify_unrecorded_volume(VolumeRole::AllocationRoot, true).as_str(),
///     "owned",
/// );
/// assert_eq!(
///     classify_unrecorded_volume(VolumeRole::Additional, false).as_str(),
///     "borrowed",
/// );
/// ```
#[must_use]
pub const fn classify_unrecorded_volume(
    role: VolumeRole,
    is_root_of_allocation: bool,
) -> Disposition {
    if matches!(role, VolumeRole::AllocationRoot) && is_root_of_allocation {
        return Disposition::Owned;
    }
    Disposition::Borrowed
}

/// Decides the disposition of a public IP the ledger never recorded.
///
/// mriya only ever creates servers with a routed dynamic address, so an
/// unrecorded dynamic address was allocated for this run and cleanup owns it;
/// recording it as borrowed would leak it. A static address may have been
/// attached later from the user's own pool, so it is borrowed and preserved.
///
/// # Parameters
///
/// - `is_dynamic`: whether the provider reports the address as dynamic.
/// - `created_by_allocation`: whether this run's create response reported the address. Ignored when
///   the address is not dynamic, because a static address is never the run's allocation.
///
/// # Returns
///
/// [`Disposition::Owned`] for a dynamic address the run created, and
/// [`Disposition::Borrowed`] otherwise.
///
/// # Examples
///
/// ```
/// use mriya::ownership::classify_unrecorded_ip;
///
/// assert_eq!(classify_unrecorded_ip(true, true).as_str(), "owned");
/// assert_eq!(classify_unrecorded_ip(false, true).as_str(), "borrowed");
/// ```
#[must_use]
pub const fn classify_unrecorded_ip(is_dynamic: bool, created_by_allocation: bool) -> Disposition {
    if is_dynamic && created_by_allocation {
        return Disposition::Owned;
    }
    Disposition::Borrowed
}

#[cfg(test)]
mod tests {
    //! Unit tests for the unrecorded-resource ownership rules.

    use super::*;

    #[test]
    fn an_allocation_root_is_owned_and_any_other_volume_is_borrowed() {
        assert_eq!(
            classify_unrecorded_volume(VolumeRole::AllocationRoot, true),
            Disposition::Owned,
            "the root created with the server belongs to the run"
        );
        assert_eq!(
            classify_unrecorded_volume(VolumeRole::Additional, true),
            Disposition::Borrowed,
            "an additional attachment is never the allocation root"
        );
        assert_eq!(
            classify_unrecorded_volume(VolumeRole::AllocationRoot, false),
            Disposition::Borrowed,
            "a root the create response did not report is not proven owned"
        );
    }

    #[test]
    fn a_dynamic_address_the_run_created_is_owned_and_everything_else_borrowed() {
        assert_eq!(
            classify_unrecorded_ip(true, true),
            Disposition::Owned,
            "a dynamic address created with the run belongs to it"
        );
        assert_eq!(
            classify_unrecorded_ip(false, true),
            Disposition::Borrowed,
            "a static address may come from the user's pool"
        );
        assert_eq!(
            classify_unrecorded_ip(true, false),
            Disposition::Borrowed,
            "an address the run did not create is not proven owned"
        );
    }
}
