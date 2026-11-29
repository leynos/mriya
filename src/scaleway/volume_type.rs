//! Mapping between Scaleway's boot-volume identifiers and the domain type.
//!
//! The domain names storage kinds neutrally. This module is the one place
//! that knows the provider's `l_ssd` and `sbs_volume` vocabulary, so a
//! configuration parser, a create payload, and a report all agree on it.

use crate::boot_volume::{BootVolumeError, BootVolumeType, ImageStorage};

/// The provider's identifier for `volume_type`.
///
/// For example, [`BootVolumeType::Local`] yields `l_ssd`.
#[must_use]
pub(crate) const fn provider_id(volume_type: BootVolumeType) -> &'static str {
    match volume_type {
        BootVolumeType::Local => "l_ssd",
        BootVolumeType::Sbs => "sbs_volume",
    }
}

/// Parses a provider identifier into the domain type.
///
/// # Errors
///
/// Returns [`BootVolumeError::UnknownType`] naming the observed value when it
/// is not one this backend can request.
///
/// For example, `l_ssd` and `sbs_volume` parse, while `b_ssd` is refused by
/// name.
pub(crate) fn parse_volume_type(value: &str) -> Result<BootVolumeType, BootVolumeError> {
    match value.trim() {
        "l_ssd" => Ok(BootVolumeType::Local),
        "sbs_volume" => Ok(BootVolumeType::Sbs),
        other => Err(BootVolumeError::UnknownType(other.to_owned())),
    }
}

/// Names the storage kinds an image can back, using provider identifiers.
///
/// For example, an image that can back both yields `l_ssd, sbs_volume`.
#[must_use]
pub(crate) fn describe_image_storage(storage: ImageStorage) -> String {
    match (storage.local, storage.sbs) {
        (true, true) => String::from("l_ssd, sbs_volume"),
        (true, false) => String::from("l_ssd"),
        (false, true) => String::from("sbs_volume"),
        (false, false) => String::from("none"),
    }
}

#[cfg(test)]
mod tests {
    //! Provider-identifier round-trips.

    use rstest::rstest;

    use super::{parse_volume_type, provider_id};
    use crate::boot_volume::{BootVolumeError, BootVolumeType};

    /// Each supported identifier round-trips through the adapter mapping.
    #[rstest]
    #[case::local("l_ssd", BootVolumeType::Local)]
    #[case::sbs("sbs_volume", BootVolumeType::Sbs)]
    fn provider_identifiers_round_trip(#[case] id: &str, #[case] kind: BootVolumeType) {
        assert_eq!(provider_id(kind), id);
        assert_eq!(parse_volume_type(id), Ok(kind));
    }

    /// An identifier the provider no longer accepts is refused by name.
    #[test]
    fn unknown_provider_identifier_is_refused() {
        assert_eq!(
            parse_volume_type("b_ssd"),
            Err(BootVolumeError::UnknownType(String::from("b_ssd")))
        );
    }
}
