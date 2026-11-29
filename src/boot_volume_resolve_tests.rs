//! Rule-table tests for the provider-neutral boot-volume resolver.
//!
//! These exercise the policy directly through its domain inputs, so every rule
//! is pinned without a provider. The Scaleway adapter's own tests then only
//! need to prove the translation.

use super::{
    BootVolumePlan,
    BootVolumeRefusal,
    BootVolumeRequest,
    BootVolumeType,
    CompatibilityDefault,
    ImageFacts,
    InstanceStorageOffer,
    Resolution,
    SBS_DEFAULT_FLOOR_BYTES,
    SizeRange,
    resolve_boot_volume,
};
use crate::boot_volume::ImageStorage;

/// One decimal gigabyte in bytes.
const GB: u64 = 1_000_000_000;

/// A type offering 20–40 GB local and a 10–100 GB general range.
fn dual_offer() -> InstanceStorageOffer {
    InstanceStorageOffer {
        local: Some(SizeRange::new(20 * GB, 40 * GB)),
        block_storage: true,
        volumes: SizeRange::new(10 * GB, 100 * GB),
        architecture: String::from("x86_64"),
    }
}

/// A type with no local storage but Block Storage.
fn sbs_only_offer() -> InstanceStorageOffer {
    InstanceStorageOffer {
        local: None,
        block_storage: true,
        volumes: SizeRange::new(10 * GB, 100 * GB),
        architecture: String::from("x86_64"),
    }
}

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

/// A local request against a type with no local storage is refused.
#[test]
fn local_request_without_local_storage_is_refused() {
    let request = BootVolumeRequest::new(BootVolumeType::Local, 30);
    let error = resolve(request, &sbs_only_offer(), dual_image())
        .expect_err("a type without local storage cannot satisfy a local request");

    assert!(
        matches!(
            error,
            BootVolumeRefusal::TypeUnavailable {
                volume_type: BootVolumeType::Local,
                ..
            }
        ),
        "{error:?}"
    );
}

/// A Block Storage request against a type that advertises no Block Storage is
/// refused.
#[test]
fn sbs_request_without_block_storage_is_refused() {
    let offer = InstanceStorageOffer {
        local: None,
        block_storage: false,
        volumes: SizeRange::new(10 * GB, 100 * GB),
        architecture: String::from("x86_64"),
    };
    let request = BootVolumeRequest::new(BootVolumeType::Sbs, 20);
    let error = resolve(request, &offer, dual_image())
        .expect_err("a type without Block Storage cannot satisfy an SBS request");

    assert!(
        matches!(
            error,
            BootVolumeRefusal::TypeUnavailable {
                volume_type: BootVolumeType::Sbs,
                ..
            }
        ),
        "{error:?}"
    );
}

/// An image that cannot back the requested type is refused, and the reason
/// names the image's own root type.
#[test]
fn image_storage_mismatch_is_refused_with_the_root_type() {
    let request = BootVolumeRequest::new(BootVolumeType::Sbs, 20);
    let local_only = image(10 * GB, ImageStorage::new(true, false), "l_ssd");
    let error = resolve(request, &dual_offer(), local_only)
        .expect_err("a local-only image cannot back Block Storage");

    assert!(
        matches!(
            error,
            BootVolumeRefusal::TypeUnavailable { ref reason, .. }
                if reason.contains("l_ssd") && reason.contains("supports l_ssd")
        ),
        "{error:?}"
    );
}

/// A size below the image's own root is refused.
#[test]
fn size_below_the_image_is_refused() {
    let request = BootVolumeRequest::new(BootVolumeType::Sbs, 10);
    let bigger = image(20 * GB, ImageStorage::new(false, true), "sbs_snapshot");
    let error = resolve(request, &dual_offer(), bigger)
        .expect_err("a 10 GB disk cannot hold a 20 GB image");

    assert!(
        matches!(
            error,
            BootVolumeRefusal::BelowImageSize {
                size_bytes: 10_000_000_000,
                image_size_bytes: 20_000_000_000,
                ..
            }
        ),
        "{error:?}"
    );
}

/// A Block Storage size outside the provider-wide range is refused and
/// reports that range.
///
/// The type's general range bounds the total of its local volumes, not its
/// Block Storage disks, so only the provider-wide range applies here.
#[test]
fn sbs_size_outside_the_provider_range_is_refused() {
    let request = BootVolumeRequest::new(BootVolumeType::Sbs, 20_000);
    let error = resolve(request, &dual_offer(), dual_image())
        .expect_err("20 TB exceeds the provider-wide Block Storage maximum");

    assert!(
        matches!(
            error,
            BootVolumeRefusal::SizeOutOfBounds {
                size_bytes: 20_000_000_000_000,
                min_size: 5_000_000_000,
                max_size: 15_000_000_000_000,
                ..
            }
        ),
        "{error:?}"
    );
}

/// A Block Storage size above the type's general maximum is still accepted,
/// because that range does not bound Block Storage.
#[test]
fn sbs_size_above_the_general_maximum_is_accepted() {
    let offer = InstanceStorageOffer {
        local: None,
        block_storage: true,
        volumes: SizeRange::new(10 * GB, 40 * GB),
        architecture: String::from("x86_64"),
    };
    let request = BootVolumeRequest::new(BootVolumeType::Sbs, 100);
    let plan = resolve(request, &offer, dual_image())
        .expect("Block Storage is bounded by the provider-wide range");

    assert_eq!(plan.size_bytes, 100 * GB);
}

/// A local size inside the per-volume range but above the general maximum is
/// refused, because a local root counts against both.
#[test]
fn local_size_above_the_general_maximum_is_refused() {
    let offer = InstanceStorageOffer {
        local: Some(SizeRange::new(10 * GB, 100 * GB)),
        block_storage: true,
        volumes: SizeRange::new(20 * GB, 40 * GB),
        architecture: String::from("x86_64"),
    };
    let request = BootVolumeRequest::new(BootVolumeType::Local, 80);
    let error = resolve(request, &offer, dual_image())
        .expect_err("80 GB exceeds the general maximum for local volumes");

    assert!(
        matches!(
            error,
            BootVolumeRefusal::SizeOutOfBounds {
                size_bytes: 80_000_000_000,
                min_size: 20_000_000_000,
                max_size: 40_000_000_000,
                ..
            }
        ),
        "{error:?}"
    );
}

/// A local default never exceeds the general maximum even when the
/// per-volume range would allow more.
#[test]
fn local_default_respects_the_general_maximum() {
    let offer = InstanceStorageOffer {
        local: Some(SizeRange::new(10 * GB, 100 * GB)),
        block_storage: true,
        volumes: SizeRange::new(20 * GB, 40 * GB),
        architecture: String::from("x86_64"),
    };
    let plan = resolve(BootVolumeRequest::default(), &offer, dual_image())
        .expect("the intersected local range is not empty");

    assert_eq!(plan.volume_type, BootVolumeType::Local);
    assert_eq!(plan.size_bytes, 40 * GB, "the general maximum binds");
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

    assert_eq!(plan.size_bytes, SBS_DEFAULT_FLOOR_BYTES);
    assert_eq!(
        plan.compatibility_default,
        CompatibilityDefault {
            volume_type: false,
            size: true,
        }
    );
}

/// An unset Block Storage size follows a larger image rather than the floor.
#[test]
fn unset_sbs_size_follows_a_larger_image() {
    let request = BootVolumeRequest {
        volume_type: Some(BootVolumeType::Sbs),
        size_gb: None,
    };
    let bigger = image(30 * GB, ImageStorage::new(false, true), "sbs_volume");
    let plan =
        resolve(request, &dual_offer(), bigger).expect("a 30 GB image needs a 30 GB default");

    assert_eq!(plan.size_bytes, 30 * GB);
}

/// A default Block Storage size rounds a non-whole-GB image up to the next
/// decimal gigabyte.
#[test]
fn unset_sbs_size_rounds_up_to_a_whole_gb() {
    let request = BootVolumeRequest {
        volume_type: Some(BootVolumeType::Sbs),
        size_gb: None,
    };
    let odd = image(30 * GB + 1, ImageStorage::new(false, true), "sbs_snapshot");
    let plan = resolve(request, &dual_offer(), odd)
        .expect("the rounded size is still inside the general range");

    assert_eq!(plan.size_bytes, 31 * GB);
}

/// A Block Storage default ignores the type's general maximum, which bounds
/// local volumes only.
#[test]
fn unset_sbs_size_ignores_the_general_maximum() {
    let offer = InstanceStorageOffer {
        local: None,
        block_storage: true,
        volumes: SizeRange::new(5 * GB, 8 * GB),
        architecture: String::from("x86_64"),
    };
    let request = BootVolumeRequest {
        volume_type: Some(BootVolumeType::Sbs),
        size_gb: None,
    };
    let plan = resolve(request, &offer, dual_image()).expect("the default is inside SBS bounds");

    assert_eq!(
        plan.size_bytes, SBS_DEFAULT_FLOOR_BYTES,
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
