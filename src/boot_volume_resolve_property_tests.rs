//! Property tests for the provider-neutral boot-volume resolver.
//!
//! The arbitrary-input properties are conditional safety checks: *if*
//! resolution succeeds, the plan must satisfy the invariants. The feasible
//! properties complement them by constructing inputs that must succeed, so a
//! resolver that rejected every request could not pass the suite.

use proptest::prelude::*;

use super::{
    BootVolumePlan,
    BootVolumeRefusal,
    BootVolumeRequest,
    BootVolumeType,
    ImageFacts,
    InstanceStorageOffer,
    Resolution,
    SizeRange,
    resolve_boot_volume,
};
use crate::boot_volume::ImageStorage;

/// One decimal gigabyte in bytes.
const GB: u64 = 1_000_000_000;

/// Size increment the fixtures use.
const ALIGNMENT: u64 = 512;

/// Upper bound for arbitrary generated sizes: 20 TB.
const MAX_BYTES: u64 = 20_000_000_000_000;

/// Provider-wide Block Storage bounds used by these fixtures.
const SBS_MIN: u64 = 5 * GB;

/// Largest provider-wide Block Storage size.
const SBS_MAX: u64 = 15_000 * GB;

/// Capacity a defaulted Block Storage volume will not go below.
const SBS_FLOOR: u64 = 10 * GB;

/// Architecture the generated requests ask for.
const ARCHITECTURE: &str = "x86_64";

/// One generated case that must resolve successfully.
#[derive(Clone, Debug)]
struct FeasibleCase {
    /// Storage the instance type offers.
    offer: InstanceStorageOffer,
    /// Facts about the selected image.
    image: ImageFacts<'static>,
    /// Explicit request the case resolves.
    request: BootVolumeRequest,
}

/// Generates an inclusive non-empty size range.
fn size_range() -> impl Strategy<Value = SizeRange> {
    (1_u64..=MAX_BYTES)
        .prop_flat_map(|min_size| (Just(min_size), min_size..=MAX_BYTES))
        .prop_map(|(min_size, max_size)| SizeRange::new(min_size, max_size))
}

/// Generates a local range of whole gigabytes, so its maximum is aligned.
fn feasible_local_range() -> impl Strategy<Value = SizeRange> {
    (1_u64..=40, 1_u64..=100).prop_map(|(lhs, rhs)| {
        let (min_gb, max_gb) = if lhs <= rhs { (lhs, rhs) } else { (rhs, lhs) };
        SizeRange::new(min_gb * GB, max_gb * GB)
    })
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
        block_storage_bounds: SizeRange::new(SBS_MIN, SBS_MAX),
        default_block_storage_floor: SBS_FLOOR,
        alignment_bytes: 512,
        volumes,
        architecture: String::from(ARCHITECTURE),
    }
}

/// Resolves `request` against `offer` for the generated image.
fn resolve(
    request: &BootVolumeRequest,
    offer: &InstanceStorageOffer,
    image: ImageFacts<'_>,
) -> Result<BootVolumePlan, BootVolumeRefusal> {
    resolve_boot_volume(Resolution {
        request,
        offer,
        image,
        requested_architecture: ARCHITECTURE,
    })
}

/// Generates an explicit case that must resolve: a whole-gigabyte local range,
/// an image no larger than one gigabyte, and a size inside the chosen type's
/// range.
fn feasible_cases() -> impl Strategy<Value = FeasibleCase> {
    (feasible_local_range(), 0_u64..=1, any::<bool>()).prop_map(|(range, image_gb, use_sbs)| {
        let min_gb = u32::try_from(
            range
                .min_size
                .checked_div(GB)
                .expect("a generated range is non-zero"),
        )
        .expect("a generated range fits in u32 gigabytes");
        let offer = offer_for_requested_architecture(Some(range), true, range);
        let image = ImageFacts {
            size_bytes: image_gb * GB,
            storage: ImageStorage::new(true, true),
            volume_type: "unified",
        };
        let request = if use_sbs {
            BootVolumeRequest {
                volume_type: Some(BootVolumeType::Sbs),
                size_gb: Some(5),
            }
        } else {
            BootVolumeRequest {
                volume_type: Some(BootVolumeType::Local),
                size_gb: Some(min_gb),
            }
        };
        FeasibleCase {
            offer,
            image,
            request,
        }
    })
}

/// A defaulted local case that must resolve, with its expected maximum.
type DefaultCase = (InstanceStorageOffer, ImageFacts<'static>, BootVolumeRequest);

/// Generates a defaulted local case that must resolve: the type's maximum is
/// whole gigabytes and the image fits below the range minimum.
fn feasible_default_local_cases() -> impl Strategy<Value = DefaultCase> {
    (feasible_local_range(), 0_u64..=1).prop_map(|(range, image_gb)| {
        let offer = offer_for_requested_architecture(Some(range), true, range);
        let image = ImageFacts {
            size_bytes: image_gb * GB,
            storage: ImageStorage::new(true, true),
            volume_type: "unified",
        };
        (offer, image, BootVolumeRequest::default())
    })
}

/// Generates a defaulted Block Storage case that must resolve: an image of at
/// most 15 TB whole gigabytes and Block Storage support.
fn feasible_default_sbs_cases() -> impl Strategy<Value = DefaultCase> {
    (0_u64..=15_000).prop_map(|image_gb| {
        let offer = offer_for_requested_architecture(None, true, SizeRange::new(1, MAX_BYTES));
        let image = ImageFacts {
            size_bytes: image_gb * GB,
            storage: ImageStorage::new(false, true),
            volume_type: "sbs_snapshot",
        };
        let request = BootVolumeRequest {
            volume_type: Some(BootVolumeType::Sbs),
            size_gb: None,
        };
        (offer, image, request)
    })
}

proptest! {
    /// Conditional safety: a successful plan never understates the image and
    /// is always aligned, over arbitrary inputs.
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
                plan.size_bytes.is_multiple_of(ALIGNMENT),
                "a plan must be 512-byte aligned"
            );
        }
    }

    /// Conditional safety: a successful plan sits inside the range that
    /// applies to its type, over arbitrary inputs.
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
                        plan.size_bytes >= SBS_MIN && plan.size_bytes <= SBS_MAX,
                        "{} is outside the provider-wide Block Storage range",
                        plan.size_bytes
                    );
                }
            }
        }
    }

    /// Feasible explicit cases must resolve, cover the image, and use the
    /// requested capacity unchanged.
    #[test]
    fn feasible_explicit_plans_resolve(case in feasible_cases()) {
        let plan = resolve(&case.request, &case.offer, case.image)
            .expect("a feasible explicit case must resolve");
        prop_assert!(plan.size_bytes >= case.image.size_bytes);
        prop_assert!(plan.size_bytes.is_multiple_of(ALIGNMENT));
        let requested = u64::from(
            case.request.size_gb.expect("the case names a size")
        ) * GB;
        prop_assert_eq!(plan.size_bytes, requested);
    }

    /// Feasible explicit cases resolve inside the range for their type.
    #[test]
    fn feasible_explicit_plans_are_inside_the_applicable_range(case in feasible_cases()) {
        let plan = resolve(&case.request, &case.offer, case.image)
            .expect("a feasible explicit case must resolve");
        match plan.volume_type {
            BootVolumeType::Local => {
                let range = case.offer.local.expect("a local plan needs a local range");
                prop_assert!(range.contains(plan.size_bytes));
            }
            BootVolumeType::Sbs => {
                prop_assert!(plan.size_bytes >= SBS_MIN && plan.size_bytes <= SBS_MAX);
            }
        }
    }

    /// A feasible defaulted local case resolves to the intersected maximum.
    #[test]
    fn feasible_default_local_plans_resolve(pair in feasible_default_local_cases()) {
        let (offer, image, request) = pair;
        let plan = resolve(&request, &offer, image)
            .expect("a feasible local default must resolve");
        prop_assert_eq!(plan.volume_type, BootVolumeType::Local);
        prop_assert_eq!(
            plan.size_bytes,
            offer.local.expect("a local offer").max_size
        );
    }

    /// A feasible defaulted Block Storage case resolves to the larger of the
    /// image and the floor.
    #[test]
    fn feasible_default_sbs_plans_resolve(pair in feasible_default_sbs_cases()) {
        let (offer, image, request) = pair;
        let plan = resolve(&request, &offer, image)
            .expect("a feasible SBS default must resolve");
        prop_assert_eq!(plan.volume_type, BootVolumeType::Sbs);
        prop_assert_eq!(plan.size_bytes, image.size_bytes.max(SBS_FLOOR));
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
            block_storage_bounds: SizeRange::new(SBS_MIN, SBS_MAX),
            default_block_storage_floor: SBS_FLOOR,
            alignment_bytes: 512,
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
