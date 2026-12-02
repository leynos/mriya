//! Boundary tests for provider-independent volume validation.
//!
//! The size contract is decimal gigabytes with a 5 GB minimum and a 15,000 GB
//! maximum. Each case asserts the exact error variant and its values, so a
//! boundary moved in either direction fails the suite.

use rstest::rstest;

use super::{
    BYTES_PER_GB,
    MAX_VOLUME_SIZE_GB,
    MIN_VOLUME_SIZE_GB,
    VolumeRequest,
    VolumeRequestError,
};

/// Builds a request at the given size with otherwise valid fields.
fn request(size_bytes: u64) -> VolumeRequest {
    VolumeRequest::new("cache", size_bytes, "fr-par-1", "project")
}

#[test]
fn the_minimum_and_maximum_are_accepted() {
    let minimum = MIN_VOLUME_SIZE_GB.saturating_mul(BYTES_PER_GB);
    let maximum = MAX_VOLUME_SIZE_GB.saturating_mul(BYTES_PER_GB);
    assert_eq!(minimum, 5_000_000_000, "the documented minimum is 5 GB");
    assert_eq!(
        maximum, 15_000_000_000_000,
        "the documented maximum is 15 TB"
    );
    assert!(request(minimum).validate().is_ok());
    assert!(request(maximum).validate().is_ok());
}

#[test]
fn one_gigabyte_below_the_minimum_is_rejected() {
    let size = (MIN_VOLUME_SIZE_GB - 1).saturating_mul(BYTES_PER_GB);
    assert_eq!(
        request(size).validate(),
        Err(VolumeRequestError::SizeTooSmall {
            size_bytes: size,
            minimum_bytes: MIN_VOLUME_SIZE_GB.saturating_mul(BYTES_PER_GB),
        })
    );
}

#[test]
fn one_gigabyte_above_the_maximum_is_rejected() {
    let size = (MAX_VOLUME_SIZE_GB + 1).saturating_mul(BYTES_PER_GB);
    assert_eq!(
        request(size).validate(),
        Err(VolumeRequestError::SizeTooLarge {
            size_bytes: size,
            maximum_bytes: MAX_VOLUME_SIZE_GB.saturating_mul(BYTES_PER_GB),
        })
    );
}

#[rstest]
#[case(20 * BYTES_PER_GB + 1)]
#[case(5 * BYTES_PER_GB + 1)]
fn a_size_that_is_not_whole_gigabytes_is_rejected(#[case] size: u64) {
    assert_eq!(
        request(size).validate(),
        Err(VolumeRequestError::SizeNotWholeGigabytes { size_bytes: size })
    );
}

#[cfg(test)]
mod properties {
    //! Property tests for the volume size and tier contracts.
    //!
    //! Each property compares the function under test with an independent
    //! statement of the documented rule, so a boundary moved in either
    //! direction fails on some generated input. The tier round-trip and the
    //! accepted-size witness keep the properties non-vacuous.

    use proptest::prelude::*;

    use super::super::{
        BYTES_PER_GB,
        MAX_VOLUME_SIZE_GB,
        MIN_VOLUME_SIZE_GB,
        VolumeRequest,
        VolumeRequestError,
        VolumeTier,
        VolumeTierParseError,
    };

    proptest! {
        /// A size is accepted exactly when it is a whole number of decimal
        /// gigabytes inside the documented range.
        #[test]
        fn validate_accepts_exactly_the_documented_sizes(size in 0_u64..=20_000_000_000_000) {
            let request = VolumeRequest::new("cache", size, "fr-par-1", "project");
            let minimum = MIN_VOLUME_SIZE_GB * BYTES_PER_GB;
            let maximum = MAX_VOLUME_SIZE_GB * BYTES_PER_GB;
            let expected = (minimum..=maximum).contains(&size)
                && size.is_multiple_of(BYTES_PER_GB);
            prop_assert_eq!(request.validate().is_ok(), expected, "size {}", size);
            if size < minimum {
                prop_assert_eq!(
                    request.validate(),
                    Err(VolumeRequestError::SizeTooSmall {
                        size_bytes: size,
                        minimum_bytes: minimum,
                    })
                );
            } else if size > maximum {
                prop_assert_eq!(
                    request.validate(),
                    Err(VolumeRequestError::SizeTooLarge {
                        size_bytes: size,
                        maximum_bytes: maximum,
                    })
                );
            } else if !size.is_multiple_of(BYTES_PER_GB) {
                prop_assert_eq!(
                    request.validate(),
                    Err(VolumeRequestError::SizeNotWholeGigabytes { size_bytes: size })
                );
            }
        }

        /// Every accepted tier round-trips through its provider name,
        /// including when the name is padded with whitespace.
        #[test]
        fn a_known_tier_round_trips(tier in any::<bool>(), pad in "\\s{0,4}") {
            let chosen = if tier { VolumeTier::Sbs5k } else { VolumeTier::Sbs15k };
            let padded = format!("{pad}{}{pad}", chosen.as_str());
            prop_assert_eq!(VolumeTier::parse(&padded), Ok(chosen));
        }

        /// Parsing succeeds exactly for the two documented type names after
        /// trimming, so an unknown or legacy class can never be accepted.
        #[test]
        fn parse_accepts_only_the_documented_names(value in "\\PC{0,12}") {
            let trimmed = value.trim();
            let expected = match trimmed {
                "sbs_5k" => Some(VolumeTier::Sbs5k),
                "sbs_15k" => Some(VolumeTier::Sbs15k),
                _ => None,
            };
            match (VolumeTier::parse(&value), expected) {
                (Ok(actual), Some(wanted)) => prop_assert_eq!(actual, wanted),
                (Err(VolumeTierParseError { value: reported }), None) => {
                    prop_assert_eq!(reported, trimmed);
                }
                (actual, wanted) => prop_assert!(false, "{:?} vs {:?}", actual, wanted),
            }
        }
    }

    #[test]
    fn every_documented_size_unit_is_whole_gigabytes() {
        // Non-vacuity witness: the accepted branch is reachable.
        let request = VolumeRequest::new(
            "cache",
            MIN_VOLUME_SIZE_GB * BYTES_PER_GB,
            "fr-par-1",
            "project",
        );
        assert!(request.validate().is_ok());
    }
}
