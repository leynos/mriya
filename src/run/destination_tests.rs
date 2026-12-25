//! Regression cases for destination-versus-cache validation.
//!
//! These cover the lexical cases that run before provisioning and the
//! guest-resolved cases that catch a remote symlink. A rejected destination
//! must stop before the mount and the transfer, leaving the cache intact.

use camino::Utf8Path;

use super::{DestinationPaths, validate_destination_paths};

/// Returns the rejection message for a destination that overlaps the mount.
fn rejection(destination: &str, cache_mount: &str) -> String {
    match validate_destination_paths::<std::io::Error>(DestinationPaths {
        destination: Utf8Path::new(destination),
        cache_mount: Utf8Path::new(cache_mount),
    }) {
        Err(crate::run::RunError::InvalidDestination { message }) => message,
        other => panic!("expected an invalid destination, got {other:?}"),
    }
}

#[test]
fn equal_destination_and_mount_are_rejected() {
    let message = rejection("/mriya", "/mriya");
    assert!(message.contains("overlaps the cache mount"), "{message}");
}

#[test]
fn nested_destinations_in_either_direction_are_rejected() {
    assert!(rejection("/mriya/baseline", "/mriya").contains("overlaps the cache mount"));
    assert!(rejection("/mriya", "/mriya/baseline").contains("overlaps the cache mount"));
}

#[test]
fn a_parent_component_that_reaches_the_mount_is_rejected() {
    let message = rejection("/tmp/../mriya/baseline", "/mriya");
    assert!(message.contains("overlaps the cache mount"), "{message}");
}

#[test]
fn a_destination_outside_the_mount_is_accepted() {
    let result: Result<(), crate::run::RunError<std::io::Error>> =
        validate_destination_paths(DestinationPaths {
            destination: Utf8Path::new("/mriya-other/baseline"),
            cache_mount: Utf8Path::new("/mriya"),
        });
    assert!(result.is_ok(), "{result:?}");
}

/// Returns the rejection message for two resolved arm destinations.
fn pair_rejection(first: &str, second: &str) -> String {
    let destinations = vec![
        camino::Utf8PathBuf::from(first),
        camino::Utf8PathBuf::from(second),
    ];
    match super::validate_arm_pair_overlap::<std::io::Error>(
        &["baseline", "candidate"],
        &destinations,
    ) {
        Err(crate::run::RunError::InvalidDestination { message }) => message,
        other => panic!("expected an invalid destination, got {other:?}"),
    }
}

#[test]
fn equal_resolved_arms_are_rejected() {
    let message = pair_rejection("/remote/path/baseline", "/remote/path/baseline");
    assert!(
        message.contains("overlaps arm `candidate`") || message.contains("overlaps arm `baseline`"),
        "{message}"
    );
}

#[test]
fn nested_resolved_arms_are_rejected_in_either_direction() {
    assert!(pair_rejection("/remote/path", "/remote/path/candidate").contains("overlaps arm"));
    assert!(pair_rejection("/remote/path/candidate", "/remote/path").contains("overlaps arm"));
}

#[test]
fn distinct_resolved_arms_are_accepted() {
    let destinations = vec![
        camino::Utf8PathBuf::from("/remote/path/baseline"),
        camino::Utf8PathBuf::from("/remote/path/candidate"),
    ];
    let result: Result<(), crate::run::RunError<std::io::Error>> =
        super::validate_arm_pair_overlap(&["baseline", "candidate"], &destinations);
    assert!(result.is_ok(), "{result:?}");
}
