//! Tests for the ownership value types and their naming rules.
//!
//! These cover the stable names journals and reports render, the deletability
//! each disposition implies, and the metadata each resource reference carries.

use super::{
    ALLOCATION_TAG_PREFIX,
    AllocationTag,
    Disposition,
    LedgerEntry,
    ResourceKind,
    ResourceRef,
    StorageFamily,
};

#[test]
fn resource_kinds_name_themselves_and_report_billability() {
    let kinds = [
        ResourceKind::Server,
        ResourceKind::InstanceVolume,
        ResourceKind::BlockVolume,
        ResourceKind::PublicIp,
        ResourceKind::Image,
        ResourceKind::SshKey,
    ];
    let names = kinds.map(ResourceKind::as_str);
    assert_eq!(
        names,
        [
            "server",
            "instance-volume",
            "block-volume",
            "public-ip",
            "image",
            "ssh-key"
        ]
    );
    for kind in kinds {
        assert_eq!(kind.to_string(), kind.as_str());
    }
    assert!(ResourceKind::Server.is_billable());
    assert!(ResourceKind::InstanceVolume.is_billable());
    assert!(ResourceKind::BlockVolume.is_billable());
    assert!(ResourceKind::PublicIp.is_billable());
    assert!(!ResourceKind::Image.is_billable());
    assert!(!ResourceKind::SshKey.is_billable());
}

#[test]
fn dispositions_name_themselves_and_only_owned_is_deletable() {
    assert_eq!(Disposition::Owned.as_str(), "owned");
    assert_eq!(Disposition::Retained.as_str(), "retained");
    assert_eq!(Disposition::Borrowed.as_str(), "borrowed");
    assert_eq!(Disposition::Retained.to_string(), "retained");
    assert_eq!(Disposition::Borrowed.to_string(), "borrowed");
    assert!(Disposition::Owned.is_deletable());
    assert!(!Disposition::Retained.is_deletable());
    assert!(!Disposition::Borrowed.is_deletable());

    let entry = LedgerEntry::new(ResourceRef::server("srv-1", "zone"), Disposition::Borrowed);
    assert!(!entry.is_deletable());
}

#[test]
fn allocation_tags_require_the_prefix_and_a_non_empty_suffix() {
    let tag = AllocationTag::parse("  mriya-alloc-abc123  ").expect("a valid tag parses");
    assert_eq!(tag.as_str(), "mriya-alloc-abc123");
    assert_eq!(tag.suffix(), "abc123");
    assert_eq!(tag.to_string(), "mriya-alloc-abc123");
    assert_eq!(
        String::from(tag.clone()),
        String::from("mriya-alloc-abc123")
    );
    assert_eq!(
        AllocationTag::try_from(String::from("mriya-alloc-abc123")).expect("a valid tag converts"),
        tag
    );

    for rejected in ["other-abc", ALLOCATION_TAG_PREFIX] {
        assert!(
            AllocationTag::parse(rejected).is_none(),
            "{rejected} must be rejected"
        );
    }
    let error = AllocationTag::try_from(String::from("nope"))
        .expect_err("an unprefixed tag cannot convert");
    assert!(error.contains("invalid allocation tag"), "{error}");
}

/// A tag carrying path syntax is a domain value: the type accepts it, and the
/// journal adapter is what refuses to use it as a filename. This case moves
/// the rejection test to the adapter while keeping the intent visible.
#[test]
fn a_tag_with_path_syntax_is_a_value_the_adapter_must_sanitize() {
    for value in ["mriya-alloc-a/b", "mriya-alloc-a\\b", "mriya-alloc-.."] {
        let tag = AllocationTag::parse(value)
            .unwrap_or_else(|| panic!("`{value}` is still a parseable tag"));
        assert!(
            !crate::recovery::JournalStore::is_safe_journal_name(&tag),
            "`{value}` must not be a safe journal filename"
        );
    }
}

#[test]
fn resource_references_expose_their_constructed_metadata() {
    let server = ResourceRef::server("srv-1", "zone");
    assert_eq!(server.kind(), ResourceKind::Server);
    assert_eq!(server.id(), "srv-1");
    assert_eq!(server.zone(), "zone");
    assert_eq!(server.storage_family(), None);
    assert_eq!(server.ip_dynamic(), None);
    assert!(server.matches(ResourceKind::Server, "srv-1"));
    assert!(!server.matches(ResourceKind::Server, "srv-2"));
    assert_eq!(server.to_string(), "server srv-1@zone");

    assert_eq!(
        ResourceRef::instance_volume("vol-1", "zone").storage_family(),
        Some(StorageFamily::Instance)
    );
    assert_eq!(
        ResourceRef::block_volume("vol-1", "zone").storage_family(),
        Some(StorageFamily::Block)
    );
    assert_eq!(
        ResourceRef::public_ip("ip-1", "zone", true).ip_dynamic(),
        Some(true)
    );
    assert_eq!(
        ResourceRef::image("img-1", "zone").kind(),
        ResourceKind::Image
    );
    assert_eq!(
        ResourceRef::ssh_key("key-1", "zone").kind(),
        ResourceKind::SshKey
    );
}
