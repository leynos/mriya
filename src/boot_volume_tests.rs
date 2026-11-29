//! Unit tests for the boot-storage domain model.

use rstest::rstest;

use super::*;

/// The domain labels its storage kinds neutrally.
#[rstest]
#[case::local(BootVolumeType::Local, "local")]
#[case::sbs(BootVolumeType::Sbs, "sbs")]
fn boot_volume_type_has_a_neutral_label(#[case] volume_type: BootVolumeType, #[case] label: &str) {
    assert_eq!(volume_type.label(), label);
}

/// The decimal conversion is exact and states its unit.
#[rstest]
#[case::one(1, 1_000_000_000)]
#[case::ten(10, 10_000_000_000)]
#[case::twenty(20, 20_000_000_000)]
#[case::max(u32::MAX, 4_294_967_295_000_000_000)]
fn decimal_gb_to_bytes_is_exact(#[case] size_gb: u32, #[case] expected: u64) {
    let bytes = decimal_gb_to_bytes(size_gb).expect("every u32 fits in u64 bytes");
    assert_eq!(bytes, expected);
}

/// The conversion is decimal, not binary, so a GB is 10^9 bytes and never the
/// 2^30 a GiB would be.
#[test]
fn decimal_gb_is_not_a_gibibyte() {
    let decimal = decimal_gb_to_bytes(10).expect("convert");
    assert_eq!(decimal, 10_000_000_000);
    assert_ne!(decimal, 10 * 1024 * 1024 * 1024);
}

/// A zero size is refused with provider-neutral wording.
#[test]
fn boot_volume_request_rejects_zero_size() {
    let request = BootVolumeRequest::new(BootVolumeType::Local, 0);
    assert_eq!(request.validate(), Err(BootVolumeError::ZeroSize));
    assert_eq!(
        BootVolumeError::ZeroSize.to_string(),
        "boot volume size must be greater than zero"
    );
}

/// Unset detection distinguishes an empty request from a partial one.
#[rstest]
#[case::unset(BootVolumeRequest::default(), true)]
#[case::type_only(
    BootVolumeRequest { volume_type: Some(BootVolumeType::Local), size_gb: None },
    false,
)]
#[case::size_only(
    BootVolumeRequest { volume_type: None, size_gb: Some(10) },
    false,
)]
#[case::both(BootVolumeRequest::new(BootVolumeType::Sbs, 10), false)]
fn boot_volume_request_reports_whether_it_is_unset(
    #[case] request: BootVolumeRequest,
    #[case] expected: bool,
) {
    assert_eq!(request.is_unset(), expected);
}

/// Any defaulted setting marks the plan as carrying a compatibility default.
#[rstest]
#[case::none(CompatibilityDefault { volume_type: false, size: false }, false)]
#[case::type_only(CompatibilityDefault { volume_type: true, size: false }, true)]
#[case::size_only(CompatibilityDefault { volume_type: false, size: true }, true)]
#[case::both(CompatibilityDefault { volume_type: true, size: true }, true)]
fn compatibility_default_reports_whether_it_applies(
    #[case] defaulted: CompatibilityDefault,
    #[case] has_default: bool,
) {
    assert_eq!(defaulted.has_default(), has_default);
}

/// A plan reports its capacity rounded up to whole decimal gigabytes.
#[rstest]
#[case::exact(20_000_000_000, 20)]
#[case::rounded_up(20_000_000_001, 21)]
fn plan_reports_rounded_up_capacity(#[case] size_bytes: u64, #[case] expected_gb: u32) {
    let plan = BootVolumePlan::new(
        BootVolumeType::Local,
        size_bytes,
        CompatibilityDefault::default(),
    );
    assert_eq!(plan.size_gb(), expected_gb);
}

/// A matching root is accepted and recorded.
#[test]
fn allocation_accepts_a_matching_root() {
    let plan = BootVolumePlan::new(
        BootVolumeType::Local,
        20_000_000_000,
        CompatibilityDefault::default(),
    );
    let root = RootVolume {
        id: String::from("vol-root"),
        volume_type: BootVolumeType::Local,
        size_bytes: 20_000_000_000,
    };
    let allocation =
        BootVolumeAllocation::verify("srv-1", &plan, root.clone()).expect("matching root");
    assert_eq!(allocation.root, root);
    assert_eq!(allocation.plan, plan);
}

/// A root that differs in type or size fails, carrying both sides as
/// structured values rather than preformatted text.
#[rstest]
#[case::wrong_type(BootVolumeType::Sbs, 20_000_000_000)]
#[case::wrong_size(BootVolumeType::Local, 21_000_000_000)]
fn allocation_rejects_a_differing_root(
    #[case] volume_type: BootVolumeType,
    #[case] size_bytes: u64,
) {
    let plan = BootVolumePlan::new(
        BootVolumeType::Local,
        20_000_000_000,
        CompatibilityDefault::default(),
    );
    let root = RootVolume {
        id: String::from("vol-root"),
        volume_type,
        size_bytes,
    };
    let error = BootVolumeAllocation::verify("srv-1", &plan, root)
        .expect_err("a differing root must be rejected");
    let BootVolumeMismatch::Differs {
        expected_type,
        expected_size_bytes,
        actual_type,
        actual_size_bytes,
        ..
    } = &error
    else {
        panic!("expected a differing-root mismatch, got {error:?}");
    };
    assert_eq!(*expected_type, BootVolumeType::Local);
    assert_eq!(*expected_size_bytes, 20_000_000_000);
    assert_eq!(*actual_type, volume_type);
    assert_eq!(*actual_size_bytes, size_bytes);
}
