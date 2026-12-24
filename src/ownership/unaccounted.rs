//! Per-address record of public addresses a create response could not account
//! for.
//!
//! A create response may report several addresses that cannot be classified:
//! an entry can carry no usable identifier, or name an allocation whose type
//! could not be verified. Keeping every entry lets recovery clear the guard
//! only after an operator resolves all of them, and keeps unresolved addresses
//! preserved as borrowed until their ownership is proven. A malformed field, a
//! legacy journal that recorded one unidentified entry, or a journal written
//! before entries were recorded leaves the number of addresses unknown, so
//! those entries require an explicit operator confirmation rather than a
//! single identifier.

use std::fmt;

/// One public address a create response reported but could not account for.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum UnaccountedPublicAddress {
    /// A reported address with a usable identifier whose ownership could not
    /// be verified.
    Identified(String),
    /// A reported address entry without a usable provider identifier.
    Unidentified,
    /// One or more reported addresses whose number could not be established.
    ///
    /// A malformed `public_ips` field or a journal written before per-address
    /// entries were recorded can represent more than one address, so no single
    /// identifier resolution can clear it.
    UnknownCount,
}

impl UnaccountedPublicAddress {
    /// Builds an identified unaccounted address, trimming surrounding
    /// whitespace.
    ///
    /// A blank identifier names no allocation, so it is recorded as
    /// [`UnaccountedPublicAddress::Unidentified`].
    ///
    /// # Parameters
    ///
    /// - `id`: provider identifier reported with the address.
    ///
    /// # Returns
    ///
    /// An identified entry carrying the trimmed identifier, or an unidentified
    /// entry when the value is blank.
    ///
    /// # Examples
    ///
    /// ```
    /// use mriya::ownership::UnaccountedPublicAddress;
    ///
    /// assert_eq!(
    ///     UnaccountedPublicAddress::identified(" ip-1 ").id(),
    ///     Some("ip-1"),
    /// );
    /// assert_eq!(UnaccountedPublicAddress::identified("   ").id(), None,);
    /// ```
    #[must_use]
    pub fn identified(id: impl Into<String>) -> Self {
        let raw = id.into();
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            Self::Unidentified
        } else {
            Self::Identified(trimmed.to_owned())
        }
    }

    /// Returns an entry for a reported address with no usable identifier.
    #[must_use]
    pub const fn unidentified() -> Self { Self::Unidentified }

    /// Returns an entry for one or more reports whose number is unknown.
    #[must_use]
    pub const fn unknown_count() -> Self { Self::UnknownCount }

    /// Returns the provider identifier, when this entry named one.
    ///
    /// # Returns
    ///
    /// `Some(id)` for an identified entry and `None` for an unidentified or
    /// unknown-count entry.
    #[must_use]
    pub const fn id(&self) -> Option<&str> {
        match self {
            Self::Identified(id) => Some(id.as_str()),
            Self::Unidentified | Self::UnknownCount => None,
        }
    }
}

impl fmt::Display for UnaccountedPublicAddress {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Identified(id) => formatter.write_str(id),
            Self::Unidentified => formatter.write_str("<unidentified>"),
            Self::UnknownCount => formatter.write_str("<unknown count>"),
        }
    }
}
