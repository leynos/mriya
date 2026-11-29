//! Rule-table tests for the provider-neutral boot-volume resolver.
//!
//! These exercise the policy directly through its domain inputs, so every rule
//! is pinned without a provider. The Scaleway adapter's own tests then only
//! need to prove the translation.

use rstest::rstest;

use super::{
    BootVolumePlan,
    BootVolumeRefusal,
    BootVolumeRequest,
    BootVolumeType,
    CompatibilityDefault,
    ImageFacts,
    InstanceStorageOffer,
    Resolution,
    SizeRange,
    resolve_boot_volume,
};
use crate::boot_volume::ImageStorage;

/// One decimal gigabyte in bytes.
const GB: u64 = 1_000_000_000;

/// Provider-wide Block Storage bounds used by these fixtures.
const SBS_MIN: u64 = 5 * GB;

/// Largest provider-wide Block Storage size.
const SBS_MAX: u64 = 15_000 * GB;

/// Capacity a defaulted Block Storage volume will not go below.
const SBS_FLOOR: u64 = 10 * GB;

/// A type offering `local` and a 10–100 GB general range.
fn offer_with_local(local: Option<SizeRange>) -> InstanceStorageOffer {
    InstanceStorageOffer {
        local,
        block_storage: true,
        block_storage_bounds: SizeRange::new(SBS_MIN, SBS_MAX),
        default_block_storage_floor: SBS_FLOOR,
        alignment_bytes: 512,
        volumes: SizeRange::new(10 * GB, 100 * GB),
        architecture: String::from("x86_64"),
    }
}

/// A type offering 20–40 GB local and a 10–100 GB general range.
fn dual_offer() -> InstanceStorageOffer { offer_with_local(Some(SizeRange::new(20 * GB, 40 * GB))) }

/// A type with no local storage but Block Storage.
fn sbs_only_offer() -> InstanceStorageOffer { offer_with_local(None) }

/// Image facts for a root of `size_bytes` reporting `volume_type`.
fn image(size_bytes: u64, storage: ImageStorage, volume_type: &'static str) -> ImageFacts<'static> {
    ImageFacts {
        size_bytes,
        storage,
        volume_type,
    }
}

/// A 10 GB image that can back either storage type.
fn dual_image() -> ImageFacts<'static> { image(10 * GB, ImageStorage::new(true, true), "unified") }

/// Resolves against the offer with the matching architecture.
fn resolve(
    request: BootVolumeRequest,
    offer: &InstanceStorageOffer,
    image: ImageFacts<'_>,
) -> Result<BootVolumePlan, BootVolumeRefusal> {
    resolve_boot_volume(Resolution {
        request: &request,
        offer,
        image,
        requested_architecture: "x86_64",
    })
}

/// An explicit local plan inside every bound is accepted unchanged.
#[test]
fn explicit_local_request_is_accepted() {
    let request = BootVolumeRequest::new(BootVolumeType::Local, 30);
    let plan = resolve(request, &dual_offer(), dual_image())
        .expect("a 30 GB local plan is inside every bound");

    assert_eq!(plan.volume_type, BootVolumeType::Local);
    assert_eq!(plan.size_bytes, 30 * GB);
    assert_eq!(plan.compatibility_default, CompatibilityDefault::default());
}

/// An explicit Block Storage plan on a type with no local storage is accepted.
#[test]
fn explicit_sbs_request_is_accepted_without_local_storage() {
    let request = BootVolumeRequest::new(BootVolumeType::Sbs, 20);
    let plan = resolve(request, &sbs_only_offer(), dual_image())
        .expect("a 20 GB Block Storage plan is inside every bound");

    assert_eq!(plan.volume_type, BootVolumeType::Sbs);
    assert_eq!(plan.size_bytes, 20 * GB);
}

/// An unset request defaults to local at the type's maximum when both the type
/// and the image can do local, recording both settings as defaulted.
#[test]
fn unset_settings_default_to_local_maximum() {
    let plan = resolve(BootVolumeRequest::default(), &dual_offer(), dual_image())
        .expect("the compatibility default should resolve");

    assert_eq!(plan.volume_type, BootVolumeType::Local);
    assert_eq!(plan.size_bytes, 40 * GB);
    assert_eq!(
        plan.compatibility_default,
        CompatibilityDefault {
            volume_type: true,
            size: true,
        }
    );
}

/// An unset Block Storage size defaults to the documented 10 GB floor.
#[test]
fn unset_sbs_size_defaults_to_the_floor() {
    let request = BootVolumeRequest {
        volume_type: Some(BootVolumeType::Sbs),
        size_gb: None,
    };
    let plan = resolve(request, &dual_offer(), dual_image())
        .expect("the Block Storage default should resolve");

    assert_eq!(plan.size_bytes, SBS_FLOOR);
    assert_eq!(
        plan.compatibility_default,
        CompatibilityDefault {
            volume_type: false,
            size: true,
        }
    );
}

/// An unset Block Storage size follows a larger image rather than the floor,
/// and rounds a non-whole-GB image up to the next decimal gigabyte.
#[rstest]
#[case::larger_image(30 * GB, 30 * GB)]
#[case::rounded_up(30 * GB + 1, 31 * GB)]
fn unset_sbs_size_follows_the_image(#[case] image_size: u64, #[case] expected: u64) {
    let request = BootVolumeRequest {
        volume_type: Some(BootVolumeType::Sbs),
        size_gb: None,
    };
    let source = image(image_size, ImageStorage::new(false, true), "sbs_snapshot");
    let plan = resolve(request, &dual_offer(), source).expect("the default should resolve");

    assert_eq!(plan.size_bytes, expected);
}

/// A Block Storage default ignores the type's general maximum, which bounds
/// local volumes only.
#[test]
fn unset_sbs_size_ignores_the_general_maximum() {
    let offer = InstanceStorageOffer {
        local: None,
        block_storage: true,
        block_storage_bounds: SizeRange::new(SBS_MIN, SBS_MAX),
        default_block_storage_floor: SBS_FLOOR,
        alignment_bytes: 512,
        volumes: SizeRange::new(5 * GB, 8 * GB),
        architecture: String::from("x86_64"),
    };
    let request = BootVolumeRequest {
        volume_type: Some(BootVolumeType::Sbs),
        size_gb: None,
    };
    let plan = resolve(request, &offer, dual_image()).expect("the default is inside SBS bounds");

    assert_eq!(
        plan.size_bytes, SBS_FLOOR,
        "the documented 10 GB floor is not clamped to the local general maximum"
    );
}

/// A local range that does not overlap the general range is refused rather
/// than producing an empty default.
#[test]
fn empty_local_range_is_refused() {
    let offer = InstanceStorageOffer {
        local: Some(SizeRange::new(GB, 2 * GB)),
        block_storage: true,
        block_storage_bounds: SizeRange::new(SBS_MIN, SBS_MAX),
        default_block_storage_floor: SBS_FLOOR,
        alignment_bytes: 512,
        volumes: SizeRange::new(10 * GB, 40 * GB),
        architecture: String::from("x86_64"),
    };
    let request = BootVolumeRequest {
        volume_type: Some(BootVolumeType::Local),
        size_gb: None,
    };
    let error = resolve(request, &offer, dual_image()).expect_err("the range is empty");

    assert!(
        matches!(
            error,
            BootVolumeRefusal::EmptyRange {
                volume_type: BootVolumeType::Local,
                ..
            }
        ),
        "{error:?}"
    );
}

/// An image larger than the Block Storage maximum is refused instead of
/// overflowing the default rounding.
#[test]
fn sbs_default_rejects_an_image_above_the_provider_maximum() {
    let offer = sbs_only_offer();
    let huge = image(u64::MAX, ImageStorage::new(false, true), "sbs_snapshot");
    let request = BootVolumeRequest {
        volume_type: Some(BootVolumeType::Sbs),
        size_gb: None,
    };
    let error = resolve(request, &offer, huge).expect_err("the image cannot fit");

    assert!(
        matches!(error, BootVolumeRefusal::ImageTooLarge { .. }),
        "{error:?}"
    );
}

/// The resolver uses the alignment the offer supplies, not a fixed 512
/// bytes.
#[test]
fn resolver_uses_the_offer_alignment() {
    let offer = InstanceStorageOffer {
        local: Some(SizeRange::new(GB, GB)),
        block_storage: true,
        block_storage_bounds: SizeRange::new(SBS_MIN, SBS_MAX),
        default_block_storage_floor: SBS_FLOOR,
        alignment_bytes: 1024,
        volumes: SizeRange::new(GB, GB),
        architecture: String::from("x86_64"),
    };
    let empty = image(0, ImageStorage::new(true, true), "unified");

    let error = resolve(BootVolumeRequest::default(), &offer, empty)
        .expect_err("one gigabyte is not a multiple of 1024 bytes");

    assert!(
        matches!(
            error,
            BootVolumeRefusal::UnalignedSize {
                alignment: 1024,
                ..
            }
        ),
        "{error:?}"
    );
}

/// A different architecture is refused before any storage rule runs.
#[test]
fn architecture_mismatch_is_refused() {
    let offer = InstanceStorageOffer {
        architecture: String::from("arm64"),
        ..dual_offer()
    };
    let error = resolve(BootVolumeRequest::default(), &offer, dual_image())
        .expect_err("an x86_64 request cannot use an arm64 type");

    assert!(
        matches!(
            error,
            BootVolumeRefusal::ArchitectureMismatch {
                ref requested_arch,
                ref offered_arch,
            } if requested_arch == "x86_64" && offered_arch == "arm64"
        ),
        "{error:?}"
    );
}

/// An unstated architecture is accepted rather than guessed at.
#[test]
fn unstated_architecture_is_accepted() {
    let offer = InstanceStorageOffer {
        architecture: String::new(),
        ..dual_offer()
    };
    resolve(BootVolumeRequest::default(), &offer, dual_image())
        .expect("an omitted architecture is not a disagreement");
}

/// A local default taken from an unaligned catalogue maximum is refused.
#[test]
fn unaligned_local_maximum_is_refused() {
    let offer = InstanceStorageOffer {
        local: Some(SizeRange::new(20 * GB, 40 * GB + 1)),
        ..dual_offer()
    };
    let error = resolve(BootVolumeRequest::default(), &offer, dual_image())
        .expect_err("a local default must be 512-byte aligned");

    assert!(
        matches!(
            error,
            BootVolumeRefusal::UnalignedSize {
                size_bytes,
                alignment: 512,
            } if size_bytes == 40 * GB + 1
        ),
        "{error:?}"
    );
}

#[path = "boot_volume_resolve_bounds_tests.rs"]
mod bounds;
