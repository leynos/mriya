//! Root-evidence classification for unrecorded server attachments.
//!
//! Cleanup must decide whether an unrecorded attachment is the volume a create
//! response reported as its root. Slot position alone is not proof: a caller
//! can replace the root after creation. These cases pin the create-time root
//! identifier as the only ownership evidence — even a server carrying the
//! allocation tag proves nothing about the volume now in slot zero — so a
//! replaced or borrowed volume is never deleted.

use rstest::rstest;

use super::{
    backend_fixture,
    cleanup_records::{classify_and_record, ledger, server, server_with_two_volumes},
};
use crate::{
    ownership::{Disposition, ResourceKind, ResourceLedger, ResourceRef},
    scaleway::{ScalewayBackend, lifecycle::records::record_server_creation},
};

/// A server carrying `tag` with the same two attachment slots.
fn server_tagged_with_two_volumes(tag: &str) -> crate::scaleway::lifecycle::models::ServerModel {
    server(&format!(
        concat!(
            r#"{{"id":"srv-1","zone":"zone","project":"proj","tags":["{tag}"],"volumes":{{"#,
            r#""0":{{"id":"root","volume_type":"l_ssd","zone":"zone"}},"#,
            r#""1":{{"id":"user","volume_type":"l_ssd","zone":"zone"}}}}}}"#,
        ),
        tag = tag
    ))
}

/// Records the root identifier a create response reported as evidence.
fn ledger_with_reported_root(reported_root_id: &str) -> crate::ownership::ResourceLedger {
    let ledger = ledger();
    ledger
        .record_creation_durable(Vec::new(), Some(reported_root_id))
        .expect("the in-memory ledger persists");
    ledger
}

#[rstest]
#[tokio::test]
async fn an_unrecorded_root_matching_the_created_root_is_owned(backend_fixture: ScalewayBackend) {
    let ledger = ledger_with_reported_root("root");
    let server = server_with_two_volumes();

    classify_and_record(&backend_fixture, &server, &ledger)
        .await
        .expect("the in-memory journal accepts the records");

    assert_eq!(
        ledger
            .find(ResourceKind::InstanceVolume, "root")
            .map(|entry| entry.disposition),
        Some(Disposition::Owned)
    );
    assert_eq!(
        ledger
            .find(ResourceKind::InstanceVolume, "user")
            .map(|entry| entry.disposition),
        Some(Disposition::Borrowed)
    );
}

#[rstest]
#[tokio::test]
async fn a_replaced_root_in_slot_zero_is_borrowed(backend_fixture: ScalewayBackend) {
    let ledger = ledger_with_reported_root("original-root");
    let server = server_with_two_volumes();

    classify_and_record(&backend_fixture, &server, &ledger)
        .await
        .expect("the in-memory journal accepts the records");

    assert_eq!(
        ledger
            .find(ResourceKind::InstanceVolume, "root")
            .map(|entry| entry.disposition),
        Some(Disposition::Borrowed),
        "slot zero alone must not prove the volume is the created root"
    );
    assert_eq!(
        ledger
            .find(ResourceKind::InstanceVolume, "user")
            .map(|entry| entry.disposition),
        Some(Disposition::Borrowed)
    );
}

#[rstest]
#[tokio::test]
async fn a_lost_root_on_a_tagged_server_is_borrowed(backend_fixture: ScalewayBackend) {
    let ledger = ledger();
    let server = server_tagged_with_two_volumes(ledger.tag().as_str());

    classify_and_record(&backend_fixture, &server, &ledger)
        .await
        .expect("the in-memory journal accepts the records");

    assert_eq!(
        ledger
            .find(ResourceKind::InstanceVolume, "root")
            .map(|entry| entry.disposition),
        Some(Disposition::Borrowed),
        "the server tag cannot prove the volume in slot zero is the created root"
    );
    assert_eq!(
        ledger
            .find(ResourceKind::InstanceVolume, "user")
            .map(|entry| entry.disposition),
        Some(Disposition::Borrowed)
    );
}

#[rstest]
#[tokio::test]
async fn a_lost_root_on_an_untagged_server_is_borrowed(backend_fixture: ScalewayBackend) {
    let ledger = ledger();
    let server = server_with_two_volumes();

    classify_and_record(&backend_fixture, &server, &ledger)
        .await
        .expect("the in-memory journal accepts the records");

    assert_eq!(
        ledger
            .find(ResourceKind::InstanceVolume, "root")
            .map(|entry| entry.disposition),
        Some(Disposition::Borrowed),
        "without create-time root evidence, slot zero proves nothing"
    );
}

/// A ledger owning the server and recording `root` as create-time evidence.
fn ledger_owning_server_with_reported_root(root: &str) -> ResourceLedger {
    let ledger = ledger();
    ledger
        .record_creation_durable(
            vec![(ResourceRef::server("srv-1", "zone"), Disposition::Owned)],
            Some(root),
        )
        .expect("the in-memory ledger persists");
    ledger
}

/// Scenario: a later tag reconciliation lists the server without its
/// attachment map or with a different volume in slot zero.
///
/// Invariant: the create-time root identifier survives and no unproven volume
/// is recorded as owned.
#[rstest]
#[case::omitted_map(r#"{"id":"srv-1","zone":"zone","project":"proj"}"#)]
#[case::replacement_root(
    r#"{"id":"srv-1","zone":"zone","project":"proj","volumes":{"0":{"id":"replacement","volume_type":"l_ssd","zone":"zone"}}}"#
)]
fn a_reconciled_listing_preserves_create_time_root_evidence(#[case] json: &str) {
    let ledger = ledger_owning_server_with_reported_root("original-root");
    let server = server(json);

    record_server_creation(&server, &ledger).expect("the in-memory ledger persists");

    assert_eq!(
        ledger.reported_root_id().as_deref(),
        Some("original-root"),
        "a later listing must not replace or clear create-time root evidence"
    );
    assert!(
        ledger
            .find(ResourceKind::InstanceVolume, "replacement")
            .is_none(),
        "a replacement attachment is not recorded by server reconciliation"
    );
}

/// Scenario: a later create record supplies another root or none.
///
/// Invariant: the first create-time evidence is retained; only the absence of
/// any evidence can be filled.
#[test]
fn a_later_creation_record_does_not_replace_recorded_root_evidence() {
    let ledger = ledger_with_reported_root("original-root");

    ledger
        .record_creation_durable(Vec::new(), Some("replacement"))
        .expect("the in-memory ledger persists");
    ledger
        .record_creation_durable(Vec::new(), None)
        .expect("the in-memory ledger persists");

    assert_eq!(ledger.reported_root_id().as_deref(), Some("original-root"));
}
