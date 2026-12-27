//! Configured-volume and format-marker retention decisions.

use mriya::{
    AllocationScope,
    AllocationTag,
    Disposition,
    LedgerEntry,
    LedgerSink,
    ResourceKind,
    ResourceRef,
    ownership::{LedgerPersistError, LedgerSnapshot},
};
use rstest::rstest;

use super::{preserve_formatted_volume, retain_configured_volume};

/// Builds an in-memory ledger in the standard test scope.
fn ledger() -> mriya::ResourceLedger {
    mriya::ResourceLedger::in_memory(AllocationScope::new("fr-par-1", "project"))
}

#[test]
fn recovery_preserves_the_marked_cache_even_when_the_root_is_recorded_first() {
    let ledger = ledger();
    // Nothing about the entry order identifies the cache: the helper's local
    // root was recorded first here, so only the marker's identifier can select
    // the right volume.
    ledger
        .record(
            ResourceRef::instance_volume("vol-root", "fr-par-1"),
            Disposition::Owned,
        )
        .expect("the in-memory ledger records the root");
    ledger
        .record(
            ResourceRef::instance_volume("vol-cache", "fr-par-1"),
            Disposition::Owned,
        )
        .expect("the in-memory ledger records the cache");
    ledger
        .mark_format_pending("vol-cache")
        .expect("the in-memory journal accepts the marker");

    preserve_formatted_volume(&ledger);

    assert_eq!(
        ledger
            .find(ResourceKind::InstanceVolume, "vol-cache")
            .map(|entry| entry.disposition),
        Some(Disposition::Retained),
        "the marked cache must be preserved regardless of entry order"
    );
    assert_eq!(
        ledger
            .find(ResourceKind::InstanceVolume, "vol-root")
            .map(|entry| entry.disposition),
        Some(Disposition::Owned),
        "the helper's local root must stay owned so cleanup deletes it"
    );
}

#[test]
fn a_legacy_format_marker_falls_back_to_the_first_recorded_volume() {
    let ledger = ledger();
    let cache = LedgerEntry::new(
        ResourceRef::instance_volume("vol-cache", "fr-par-1"),
        Disposition::Owned,
    );
    let root = LedgerEntry::new(
        ResourceRef::instance_volume("vol-root", "fr-par-1"),
        Disposition::Owned,
    );
    // A journal written before the marker carried an identifier recorded the
    // cache first, then the helper root; that order is its compatibility
    // contract.
    ledger
        .restore_snapshot(LedgerSnapshot {
            allocation: ledger.tag(),
            scope: ledger.scope(),
            entries: vec![cache, root],
            outcome_unknown: false,
            pending_create: None,
            format_pending: true,
            format_pending_volume: None,
            reported_root_id: None,
            attachment_uncertain: None,
            root_unproven: false,
            public_addresses_unaccounted: false,
            unaccounted_public_addresses: Vec::new(),
        })
        .expect("the in-memory ledger accepts the legacy snapshot");

    preserve_formatted_volume(&ledger);

    assert_eq!(
        ledger
            .find(ResourceKind::InstanceVolume, "vol-cache")
            .map(|entry| entry.disposition),
        Some(Disposition::Retained),
        "a legacy marker preserves the first recorded volume"
    );
    assert_eq!(
        ledger
            .find(ResourceKind::InstanceVolume, "vol-root")
            .map(|entry| entry.disposition),
        Some(Disposition::Owned),
        "the fallback must still leave the helper root owned"
    );
}

#[test]
fn a_marked_volume_that_is_not_recorded_preserves_nothing() {
    let ledger = ledger();
    ledger
        .record(
            ResourceRef::instance_volume("vol-root", "fr-par-1"),
            Disposition::Owned,
        )
        .expect("the in-memory ledger records the root");
    ledger
        .mark_format_pending("vol-missing")
        .expect("the in-memory journal accepts the marker");

    preserve_formatted_volume(&ledger);

    assert_eq!(
        ledger
            .find(ResourceKind::InstanceVolume, "vol-root")
            .map(|entry| entry.disposition),
        Some(Disposition::Owned),
        "a named marker must never fall back to the helper root"
    );
}

#[test]
fn a_configured_formatted_cache_does_not_preserve_the_root() {
    let ledger = ledger();
    ledger
        .record(
            ResourceRef::instance_volume("vol-cache", "fr-par-1"),
            Disposition::Owned,
        )
        .expect("the in-memory ledger records the cache");
    ledger
        .record(
            ResourceRef::instance_volume("vol-root", "fr-par-1"),
            Disposition::Owned,
        )
        .expect("the in-memory ledger records the root");
    ledger
        .mark_format_pending("vol-cache")
        .expect("the in-memory journal accepts the marker");

    // The configured-ID policy promotes the cache first; the format policy
    // must still recognize it as the cache and leave the root alone.
    let warnings = retain_configured_volume(&ledger, Some("vol-cache"));
    assert!(
        warnings.is_empty(),
        "a successful promotion must warn about nothing: {warnings:?}"
    );
    preserve_formatted_volume(&ledger);

    assert_eq!(
        ledger
            .find(ResourceKind::InstanceVolume, "vol-cache")
            .map(|entry| entry.disposition),
        Some(Disposition::Retained)
    );
    assert_eq!(
        ledger
            .find(ResourceKind::InstanceVolume, "vol-root")
            .map(|entry| entry.disposition),
        Some(Disposition::Owned),
        "the configured cache must not cause the root to be preserved"
    );
}

#[test]
fn a_format_marker_without_an_instance_volume_changes_nothing() {
    let ledger = ledger();
    ledger
        .record(ResourceRef::server("srv-1", "fr-par-1"), Disposition::Owned)
        .expect("the in-memory ledger records the server");
    ledger
        .mark_format_pending("vol-cache")
        .expect("the in-memory journal accepts the marker");

    preserve_formatted_volume(&ledger);

    assert_eq!(
        ledger
            .find(ResourceKind::Server, "srv-1")
            .map(|entry| entry.disposition),
        Some(Disposition::Owned)
    );
    assert_eq!(
        ledger.entries_with(Disposition::Retained),
        Vec::new(),
        "a format marker without an instance volume must retain nothing"
    );
}

#[rstest]
#[case::matching(Some("vol-1"), Disposition::Retained)]
#[case::other(Some("vol-2"), Disposition::Owned)]
#[case::unset(None, Disposition::Owned)]
fn recovery_retains_only_the_configured_owned_volume(
    #[case] configured: Option<&str>,
    #[case] expected: Disposition,
) {
    let ledger = ledger();
    ledger
        .record(
            ResourceRef::instance_volume("vol-1", "fr-par-1"),
            Disposition::Owned,
        )
        .expect("the in-memory ledger persists");

    let _warnings = retain_configured_volume(&ledger, configured);

    assert_eq!(
        ledger
            .find(ResourceKind::InstanceVolume, "vol-1")
            .map(|entry| entry.disposition),
        Some(expected)
    );
}

/// A failing journal sink cannot record the retention, so the promotion is
/// reported rather than discarded.
///
/// The in-memory disposition still becomes `Retained`, so cleanup in this
/// process preserves the volume; the warning is what tells the operator that
/// the durable journal may still say `Owned`.
#[test]
fn a_failed_retention_promotion_is_reported() {
    let ledger = mriya::ResourceLedger::with_tag(
        AllocationScope::new("fr-par-1", "project"),
        AllocationTag::generate(),
        Some(std::sync::Arc::new(FailingSink)),
    );
    ledger.record_tolerant(
        ResourceRef::instance_volume("vol-1", "fr-par-1"),
        Disposition::Owned,
    );

    let warnings = retain_configured_volume(&ledger, Some("vol-1"));

    assert_eq!(
        ledger
            .find(ResourceKind::InstanceVolume, "vol-1")
            .map(|entry| entry.disposition),
        Some(Disposition::Retained),
        "the in-memory disposition must still preserve the volume"
    );
    assert_eq!(
        warnings.len(),
        1,
        "the failed retention must be reported: {warnings:?}"
    );
    let warning = warnings.first().expect("one failed retention warning");
    assert_eq!(warning.volume_id, "vol-1");
    assert!(
        warning.error.to_string().contains("disk full"),
        "the warning must carry the promotion failure: {warning:?}"
    );
}

/// Journal sink whose writes always fail, so a promotion cannot be persisted.
#[derive(Debug)]
struct FailingSink;

impl LedgerSink for FailingSink {
    fn persist(&self, _snapshot: &LedgerSnapshot) -> Result<(), LedgerPersistError> {
        Err(LedgerPersistError::new("disk full"))
    }
}
