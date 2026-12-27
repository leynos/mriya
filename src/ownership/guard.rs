//! Create-time uncertainty guards recorded with an allocation.
//!
//! Each field names an independent reason cleanup must keep an owned server
//! undeleted. They are combined in one value so the guards travel with the
//! entries and reported root in a single durable snapshot.

use super::unaccounted::UnaccountedPublicAddress;

/// Create-time uncertainty guards recorded with an allocation.
///
/// Each field names an independent reason cleanup must keep an owned server
/// undeleted. They are combined in one value so the guards travel with the
/// entries and reported root in a single durable snapshot.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct CreateGuards {
    /// Whether the create-time root volume could not be proven.
    pub root_unproven: bool,
    /// Public addresses the create response reported that could not be
    /// accounted for.
    pub unaccounted_public_addresses: Vec<UnaccountedPublicAddress>,
}
