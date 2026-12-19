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

/// Reports whether an unrecorded volume at `role` is proven this run's root.
///
/// This is the create-time-evidence rule. A volume is the run's allocation root
/// only when the provider's create response for *this run* reported that same
/// volume identifier as the server's root. The provider's attachment index is
/// not evidence on its own: a different volume can occupy slot `"0"` after the
/// original root was created, and treating it as owned would delete data the
/// run never created.
///
/// # Parameters
///
/// - `role`: which slot the volume currently occupies on the server.
/// - `reported_root_id`: the volume identifier this run's create response reported as the server's
///   root, or `None` when it reported none.
/// - `volume_id`: identifier of the volume being classified.
///
/// # Returns
///
/// `true` only for [`VolumeRole::AllocationRoot`] when `reported_root_id` names
/// exactly `volume_id`.
///
/// # Examples
///
/// ```
/// use mriya::ownership::{VolumeRole, is_proven_allocation_root};
///
/// // The create response reported this volume as the root.
/// assert!(is_proven_allocation_root(
///     VolumeRole::AllocationRoot,
///     Some("vol-root"),
///     "vol-root",
/// ));
/// // Slot "0" alone proves nothing: the root may have been replaced.
/// assert!(!is_proven_allocation_root(
///     VolumeRole::AllocationRoot,
///     Some("vol-root"),
///     "vol-other",
/// ));
/// // An additional attachment is never the allocation's root.
/// assert!(!is_proven_allocation_root(
///     VolumeRole::Additional,
///     Some("vol-other"),
///     "vol-other",
/// ));
/// ```
#[must_use]
pub fn is_proven_allocation_root(
    role: VolumeRole,
    reported_root_id: Option<&str>,
    volume_id: &str,
) -> bool {
    matches!(role, VolumeRole::AllocationRoot) && reported_root_id == Some(volume_id)
}

/// Decides the disposition of a volume the ledger never recorded.
///
/// A volume the create response reported as this run's root is cleanup's own
/// allocation, so it owns it and may delete it. Any other unrecorded volume —
/// including one merely sitting at slot `"0"` — may have been attached by the
/// user, so it is borrowed and only ever detached.
///
/// # Parameters
///
/// - `role`: which slot the volume occupies on the server.
/// - `is_root_of_allocation`: whether the provider's create response for this run reported the
///   volume as the server's root. Ignored for [`VolumeRole::Additional`], because an additional
///   attachment is never the allocation's root. Callers that have the identifiers should compute
///   this with [`is_proven_allocation_root`].
///
/// # Returns
///
/// [`Disposition::Owned`] for an allocation root the create response reported,
/// and [`Disposition::Borrowed`] otherwise.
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
///     classify_unrecorded_volume(VolumeRole::AllocationRoot, false).as_str(),
///     "borrowed",
/// );
/// assert_eq!(
///     classify_unrecorded_volume(VolumeRole::Additional, true).as_str(),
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

/// Reconciles a root whose create-time identifier the journal no longer holds.
///
/// A journal that lost its root entry — for example a crash between recording
/// the server and its root — must still clean that root up, as the documented
/// contract intends. The root's identifier is gone with the entry, so the
/// adapter reconciles the volume against the run's allocation tag on the
/// *server*: mriya writes that tag to the server before it creates it, the
/// provider reports the tags a server carries, and the root at slot `"0"` of a
/// server carrying this run's tag is the volume the provider created with that
/// server.
///
/// The rule stays conservative. A volume is owned only when it occupies the
/// root slot *and* its server carries exactly this run's tag. A volume at slot
/// `"0"` of an untagged server, or a non-root attachment, is borrowed. This
/// function is only the fallback for a snapshot that recorded no root
/// identifier; when the journal does record one, use
/// [`is_proven_allocation_root`] so a replaced root is never mistaken for the
/// original.
///
/// # Parameters
///
/// - `role`: which slot the volume occupies on the server.
/// - `server_carries_allocation_tag`: whether the refreshed server carries this run's allocation
///   tag.
///
/// # Returns
///
/// [`Disposition::Owned`] for the root of a tagged server, and
/// [`Disposition::Borrowed`] otherwise.
///
/// # Examples
///
/// ```
/// use mriya::ownership::{VolumeRole, classify_unrecorded_root_without_id};
///
/// // A tagged server's root, whose journal entry was lost, is still owned.
/// assert_eq!(
///     classify_unrecorded_root_without_id(VolumeRole::AllocationRoot, true).as_str(),
///     "owned",
/// );
/// // An untagged server's root may be someone else's.
/// assert_eq!(
///     classify_unrecorded_root_without_id(VolumeRole::AllocationRoot, false).as_str(),
///     "borrowed",
/// );
/// ```
#[must_use]
pub const fn classify_unrecorded_root_without_id(
    role: VolumeRole,
    server_carries_allocation_tag: bool,
) -> Disposition {
    if matches!(role, VolumeRole::AllocationRoot) && server_carries_allocation_tag {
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
