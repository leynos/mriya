//! Root-evidence classification for unrecorded server attachments.
//!
//! Cleanup must decide whether an unrecorded attachment is the volume a create
//! response reported as its root. Slot position alone is not proof: a caller
//! can replace the root after creation. These cases pin the three sources of
//! evidence — the reported root identifier recorded at create time, the
//! allocation tag on a legacy journal, and the absence of both — so a
//! replaced or borrowed volume is never deleted.

use rstest::rstest;

use super::{
    backend_fixture,
    cleanup_records::{ledger, server, server_with_two_volumes},
};
use crate::{
    ownership::{Disposition, ResourceKind},
    scaleway::{ScalewayBackend, lifecycle::records::classify_unrecorded},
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

    classify_unrecorded(&backend_fixture, &server, &ledger)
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

    classify_unrecorded(&backend_fixture, &server, &ledger)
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
async fn a_lost_root_on_a_tagged_server_is_owned(backend_fixture: ScalewayBackend) {
    let ledger = ledger();
    let server = server_tagged_with_two_volumes(ledger.tag().as_str());

    classify_unrecorded(&backend_fixture, &server, &ledger)
        .await
        .expect("the in-memory journal accepts the records");

    assert_eq!(
        ledger
            .find(ResourceKind::InstanceVolume, "root")
            .map(|entry| entry.disposition),
        Some(Disposition::Owned),
        "a legacy journal without root evidence reconciles by allocation tag"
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

    classify_unrecorded(&backend_fixture, &server, &ledger)
        .await
        .expect("the in-memory journal accepts the records");

    assert_eq!(
        ledger
            .find(ResourceKind::InstanceVolume, "root")
            .map(|entry| entry.disposition),
        Some(Disposition::Borrowed),
        "without create evidence or the allocation tag, slot zero proves nothing"
    );
}
