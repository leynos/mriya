//! Refusal and bound tests for the provider-neutral boot-volume resolver.
//!
//! These cases pin which range applies to which storage type. Shared
//! helpers live in the parent test module, so each case reads as one
//! request and one outcome.

use super::*;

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
        block_storage_bounds: SizeRange::new(SBS_MIN, SBS_MAX),
        default_block_storage_floor: SBS_FLOOR,
        alignment_bytes: 512,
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
            BootVolumeRefusal::TypeUnavailable {
                reason: crate::boot_volume::TypeUnavailableReason::ImageCannotBack {
                    ref image_volume_type,
                    supported,
                },
                ..
            } if image_volume_type == "l_ssd"
                && supported == ImageStorage::new(true, false)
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
        block_storage_bounds: SizeRange::new(SBS_MIN, SBS_MAX),
        default_block_storage_floor: SBS_FLOOR,
        alignment_bytes: 512,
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
        block_storage_bounds: SizeRange::new(SBS_MIN, SBS_MAX),
        default_block_storage_floor: SBS_FLOOR,
        alignment_bytes: 512,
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
        block_storage_bounds: SizeRange::new(SBS_MIN, SBS_MAX),
        default_block_storage_floor: SBS_FLOOR,
        alignment_bytes: 512,
        volumes: SizeRange::new(20 * GB, 40 * GB),
        architecture: String::from("x86_64"),
    };
    let plan = resolve(BootVolumeRequest::default(), &offer, dual_image())
        .expect("the intersected local range is not empty");

    assert_eq!(plan.volume_type, BootVolumeType::Local);
    assert_eq!(plan.size_bytes, 40 * GB, "the general maximum binds");
}
