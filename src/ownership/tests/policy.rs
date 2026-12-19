//! Domain policy for resources a run did not record.
//!
//! These cases pin the ownership rules themselves, independent of any
//! provider. The adapter tests pin only the translation from a provider index
//! or flag onto the facts these functions take.

use rstest::rstest;

use super::super::{
    Disposition,
    VolumeRole,
    classify_unrecorded_ip,
    classify_unrecorded_root_without_id,
    classify_unrecorded_volume,
    is_proven_allocation_root,
};

#[rstest]
#[case::allocation_root(VolumeRole::AllocationRoot, true, Disposition::Owned)]
#[case::additional_volume(VolumeRole::Additional, true, Disposition::Borrowed)]
#[case::unproven_root(VolumeRole::AllocationRoot, false, Disposition::Borrowed)]
fn an_unrecorded_volume_follows_its_role_and_provenance(
    #[case] role: VolumeRole,
    #[case] is_root_of_allocation: bool,
    #[case] expected: Disposition,
) {
    assert_eq!(
        classify_unrecorded_volume(role, is_root_of_allocation),
        expected
    );
}

#[rstest]
#[case::dynamic_created(true, true, Disposition::Owned)]
#[case::static_created(false, true, Disposition::Borrowed)]
#[case::dynamic_not_created(true, false, Disposition::Borrowed)]
#[case::static_not_created(false, false, Disposition::Borrowed)]
fn an_unrecorded_ip_follows_its_mode_and_provenance(
    #[case] is_dynamic: bool,
    #[case] created_by_allocation: bool,
    #[case] expected: Disposition,
) {
    assert_eq!(
        classify_unrecorded_ip(is_dynamic, created_by_allocation),
        expected
    );
}

/// Only an owned disposition is deletable, so the borrowed outcome of every
/// conservative rule also protects the resource.
#[test]
fn a_borrowed_classification_is_never_deletable() {
    for disposition in [
        classify_unrecorded_volume(VolumeRole::Additional, true),
        classify_unrecorded_volume(VolumeRole::AllocationRoot, false),
        classify_unrecorded_ip(false, true),
        classify_unrecorded_root_without_id(VolumeRole::AllocationRoot, false),
    ] {
        assert_eq!(disposition, Disposition::Borrowed);
        assert!(!disposition.is_deletable());
    }
}

/// Create-time evidence, not slot position, decides an unrecorded root.
#[rstest]
#[case::same_identifier(Some("vol-root"), "vol-root", Disposition::Owned)]
#[case::replaced_root(Some("vol-root"), "vol-other", Disposition::Borrowed)]
#[case::no_recorded_root(None, "vol-root", Disposition::Borrowed)]
fn an_unrecorded_root_requires_create_time_evidence(
    #[case] reported_root: Option<&str>,
    #[case] volume_id: &str,
    #[case] expected: Disposition,
) {
    let proven = is_proven_allocation_root(VolumeRole::AllocationRoot, reported_root, volume_id);
    assert_eq!(
        classify_unrecorded_volume(VolumeRole::AllocationRoot, proven),
        expected
    );
}

/// A root whose journal entry was lost is reconciled against the server's tag.
#[rstest]
#[case::tagged(VolumeRole::AllocationRoot, true, Disposition::Owned)]
#[case::untagged(VolumeRole::AllocationRoot, false, Disposition::Borrowed)]
#[case::additional(VolumeRole::Additional, true, Disposition::Borrowed)]
fn a_lost_root_follows_the_server_allocation_tag(
    #[case] role: VolumeRole,
    #[case] tagged: bool,
    #[case] expected: Disposition,
) {
    assert_eq!(classify_unrecorded_root_without_id(role, tagged), expected);
}
