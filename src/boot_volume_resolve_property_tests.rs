//! Property tests for the provider-neutral boot-volume resolver.
//!
//! The properties are invariants every successful plan must satisfy, plus the
//! exact characterization of the two default sizes. They are sampled evidence,
//! not proof: the rule-table tests pin the individual branch decisions.

use proptest::prelude::*;

use super::{
    BootVolumeRefusal,
    BootVolumeRequest,
    BootVolumeType,
    ImageFacts,
    InstanceStorageOffer,
    Resolution,
    SBS_DEFAULT_FLOOR_BYTES,
    SBS_MAX_SIZE_BYTES,
    SBS_MIN_SIZE_BYTES,
    SIZE_ALIGNMENT_BYTES,
    SizeRange,
    resolve_boot_volume,
};
use crate::boot_volume::ImageStorage;

/// One decimal gigabyte in bytes.
const GB: u64 = 1_000_000_000;

/// Upper bound for generated sizes: 20 TB, above the 15 TB Block Storage cap.
const MAX_BYTES: u64 = 20_000_000_000_000;

/// Architecture the generated requests ask for.
const ARCHITECTURE: &str = "x86_64";

/// Generates an inclusive non-empty size range.
fn size_range() -> impl Strategy<Value = SizeRange> {
    (1_u64..=MAX_BYTES)
        .prop_flat_map(|min_size| (Just(min_size), min_size..=MAX_BYTES))
        .prop_map(|(min_size, max_size)| SizeRange::new(min_size, max_size))
}

/// Generates an offer for the requested architecture.
fn offer_for_requested_architecture(
    local: Option<SizeRange>,
    block_storage: bool,
    volumes: SizeRange,
) -> InstanceStorageOffer {
    InstanceStorageOffer {
        local,
        block_storage,
        volumes,
        architecture: String::from(ARCHITECTURE),
    }
}

/// Resolves `request` against `offer` for the generated image.
fn resolve(
    request: &BootVolumeRequest,
    offer: &InstanceStorageOffer,
    image: ImageFacts<'_>,
) -> Result<crate::boot_volume::BootVolumePlan, BootVolumeRefusal> {
    resolve_boot_volume(Resolution {
        request,
        offer,
        image,
        requested_architecture: ARCHITECTURE,
    })
}

proptest! {
    /// A successful plan never understates the image and is always aligned.
    #[test]
    fn successful_plans_cover_the_image_and_are_aligned(
        local in prop::option::of(size_range()),
        block_storage in any::<bool>(),
        volumes in size_range(),
        image_size in 0_u64..=MAX_BYTES,
        image_local in any::<bool>(),
        image_sbs in any::<bool>(),
        volume_type in prop::option::of(prop_oneof![
            Just(BootVolumeType::Local),
            Just(BootVolumeType::Sbs),
        ]),
        size_gb in prop::option::of(1_u32..=20_000),
    ) {
        let offer = offer_for_requested_architecture(local, block_storage, volumes);
        let image = ImageFacts {
            size_bytes: image_size,
            storage: ImageStorage::new(image_local, image_sbs),
            volume_type: "fixture",
        };
        let request = BootVolumeRequest { volume_type, size_gb };

        if let Ok(plan) = resolve(&request, &offer, image) {
            prop_assert!(
                plan.size_bytes >= image_size,
                "a plan must cover the image: {} < {image_size}",
                plan.size_bytes
            );
            prop_assert!(
                plan.size_bytes.is_multiple_of(SIZE_ALIGNMENT_BYTES),
                "a plan must be 512-byte aligned"
            );
        }
    }

    /// A successful plan sits inside the range that applies to its type.
    #[test]
    fn successful_plans_are_inside_the_applicable_range(
        local in prop::option::of(size_range()),
        block_storage in any::<bool>(),
        volumes in size_range(),
        image_size in 0_u64..=MAX_BYTES,
        image_local in any::<bool>(),
        image_sbs in any::<bool>(),
        volume_type in prop::option::of(prop_oneof![
            Just(BootVolumeType::Local),
            Just(BootVolumeType::Sbs),
        ]),
        size_gb in prop::option::of(1_u32..=20_000),
    ) {
        let offer = offer_for_requested_architecture(local, block_storage, volumes);
        let image = ImageFacts {
            size_bytes: image_size,
            storage: ImageStorage::new(image_local, image_sbs),
            volume_type: "fixture",
        };
        let request = BootVolumeRequest { volume_type, size_gb };

        if let Ok(plan) = resolve(&request, &offer, image) {
            match plan.volume_type {
                BootVolumeType::Local => {
                    let range = local.expect("a local plan needs a local range");
                    let min_size = range.min_size.max(volumes.min_size);
                    let max_size = range.max_size.min(volumes.max_size);
                    prop_assert!(
                        plan.size_bytes >= min_size && plan.size_bytes <= max_size,
                        "{} is outside the intersected {min_size}..={max_size}",
                        plan.size_bytes
                    );
                }
                BootVolumeType::Sbs => {
                    prop_assert!(block_storage, "an SBS plan needs Block Storage");
                    prop_assert!(
                        plan.size_bytes >= SBS_MIN_SIZE_BYTES
                            && plan.size_bytes <= SBS_MAX_SIZE_BYTES,
                        "{} is outside the provider-wide Block Storage range",
                        plan.size_bytes
                    );
                }
            }
        }
    }

    /// The default Block Storage size is the smallest whole gigabyte at or
    /// above the larger of the image and the documented floor, bounded by the
    /// provider-wide Block Storage range.
    #[test]
    fn default_sbs_size_is_the_smallest_whole_gb_above_the_floor(
        volumes in size_range(),
        image_size in 0_u64..=MAX_BYTES,
        image_local in any::<bool>(),
    ) {
        let offer = offer_for_requested_architecture(None, true, volumes);
        let image = ImageFacts {
            size_bytes: image_size,
            storage: ImageStorage::new(image_local, true),
            volume_type: "fixture",
        };
        let request = BootVolumeRequest {
            volume_type: Some(BootVolumeType::Sbs),
            size_gb: None,
        };

        if let Ok(plan) = resolve(&request, &offer, image) {
            let min_size = SBS_MIN_SIZE_BYTES;
            let max_size = SBS_MAX_SIZE_BYTES;
            let floor = image_size.max(SBS_DEFAULT_FLOOR_BYTES);
            let expected = floor.div_ceil(GB) * GB;
            prop_assert_eq!(
                plan.size_bytes,
                expected.clamp(min_size, max_size)
            );
        }
    }

    /// The default local size is the largest size both the per-volume and
    /// general ranges allow.
    #[test]
    fn default_local_size_is_the_intersected_maximum(
        local in size_range(),
        volumes in size_range(),
        image_size in 0_u64..=MAX_BYTES,
        image_sbs in any::<bool>(),
    ) {
        let offer = offer_for_requested_architecture(Some(local), true, volumes);
        let image = ImageFacts {
            size_bytes: image_size,
            storage: ImageStorage::new(true, image_sbs),
            volume_type: "fixture",
        };
        let request = BootVolumeRequest::default();

        if let Ok(plan) = resolve(&request, &offer, image) {
            prop_assert_eq!(plan.volume_type, BootVolumeType::Local);
            prop_assert_eq!(
                plan.size_bytes,
                local.max_size.min(volumes.max_size)
            );
        }
    }

    /// An explicit size is used unchanged whenever resolution succeeds.
    #[test]
    fn explicit_size_is_used_unchanged(
        local in prop::option::of(size_range()),
        block_storage in any::<bool>(),
        volumes in size_range(),
        image_size in 0_u64..=MAX_BYTES,
        image_local in any::<bool>(),
        image_sbs in any::<bool>(),
        volume_type in prop::option::of(prop_oneof![
            Just(BootVolumeType::Local),
            Just(BootVolumeType::Sbs),
        ]),
        size_gb in 1_u32..=20_000,
    ) {
        let offer = offer_for_requested_architecture(local, block_storage, volumes);
        let image = ImageFacts {
            size_bytes: image_size,
            storage: ImageStorage::new(image_local, image_sbs),
            volume_type: "fixture",
        };
        let request = BootVolumeRequest {
            volume_type,
            size_gb: Some(size_gb),
        };

        if let Ok(plan) = resolve(&request, &offer, image) {
            prop_assert_eq!(plan.size_bytes, u64::from(size_gb) * GB);
        }
    }

    /// A local request is always refused when the type offers no local storage.
    #[test]
    fn local_request_without_local_storage_is_always_refused(
        block_storage in any::<bool>(),
        volumes in size_range(),
        image_size in 0_u64..=MAX_BYTES,
    ) {
        let offer = offer_for_requested_architecture(None, block_storage, volumes);
        let image = ImageFacts {
            size_bytes: image_size,
            storage: ImageStorage::new(true, true),
            volume_type: "unified",
        };
        let request = BootVolumeRequest::new(BootVolumeType::Local, 20);
        let outcome = resolve(&request, &offer, image);

        prop_assert!(
            matches!(
                outcome,
                Err(BootVolumeRefusal::TypeUnavailable {
                    volume_type: BootVolumeType::Local,
                    ..
                })
            ),
            "unexpected outcome: {outcome:?}"
        );
    }

    /// A stated architecture that differs is always refused, whatever the
    /// storage request.
    #[test]
    fn architecture_mismatch_is_always_refused(
        offered in prop_oneof![Just("arm64"), Just("riscv64")],
        size_gb in prop::option::of(1_u32..=20_000),
    ) {
        let offer = InstanceStorageOffer {
            local: Some(SizeRange::new(10 * GB, 100 * GB)),
            block_storage: true,
            volumes: SizeRange::new(10 * GB, 100 * GB),
            architecture: String::from(offered),
        };
        let image = ImageFacts {
            size_bytes: 10 * GB,
            storage: ImageStorage::new(true, true),
            volume_type: "unified",
        };
        let request = BootVolumeRequest {
            volume_type: None,
            size_gb,
        };
        let outcome = resolve(&request, &offer, image);

        prop_assert!(
            matches!(outcome, Err(BootVolumeRefusal::ArchitectureMismatch { .. })),
            "unexpected outcome: {outcome:?}"
        );
    }
}
