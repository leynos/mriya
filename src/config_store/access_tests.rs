//! Unit tests for the ownership and group refusal decisions.

use camino::Utf8Path;

use super::{ConfigStoreError, ownership_error};

/// Same owner and group is accepted.
#[test]
fn ownership_unchanged_is_accepted() {
    let path = Utf8Path::new("mriya.toml");
    assert!(
        ownership_error((1000, 1000), (1000, 1000), path).is_ok(),
        "identical ownership must be accepted"
    );
}

/// A different owner is refused as `OwnershipChanged`.
#[test]
fn a_different_owner_is_refused() {
    let path = Utf8Path::new("mriya.toml");
    let err = ownership_error((1000, 1000), (0, 1000), path)
        .expect_err("a different owner must be refused");
    assert!(
        matches!(err, ConfigStoreError::OwnershipChanged { path: ref refused } if refused == path),
        "unexpected error: {err:?}"
    );
}

/// A different group is refused as `GroupChanged` when the owner matches.
#[test]
fn a_different_group_is_refused() {
    let path = Utf8Path::new("mriya.toml");
    let err = ownership_error((1000, 1000), (1000, 2000), path)
        .expect_err("a different group must be refused");
    assert!(
        matches!(err, ConfigStoreError::GroupChanged { path: ref refused } if refused == path),
        "unexpected error: {err:?}"
    );
}
