//! Create-time uncertainty guards recorded with an allocation.
//!
//! Each flag names an independent reason cleanup must keep an owned server
//! undeleted. They are combined in one value so the guards travel with the
//! entries and reported root in a single durable snapshot.

/// Create-time uncertainty guards recorded with an allocation.
///
/// Each flag names an independent reason cleanup must keep an owned server
/// undeleted. They are combined in one value so the guards travel with the
/// entries and reported root in a single durable snapshot.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) struct CreateGuards {
    /// Whether the create-time root volume could not be proven.
    pub root_unproven: bool,
    /// Whether a reported public address could not be accounted for.
    pub public_addresses_unaccounted: bool,
}
