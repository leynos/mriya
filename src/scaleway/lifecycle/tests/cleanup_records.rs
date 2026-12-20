//! Recording and classifying resources for ownership-aware cleanup.
//!
//! Creation records what the provider allocated; cleanup then refreshes the
//! server and decides what an entry it has never seen must mean. These cases
//! pin those decisions, because recording the wrong disposition either leaks a
//! resource or deletes the user's volume.

use rstest::rstest;

use super::backend_fixture;
use crate::{
    ownership::{
        AllocationScope,
        Disposition,
        ResourceKind,
        ResourceLedger,
        ResourceRef,
        StorageFamily,
    },
    scaleway::{
        ScalewayBackend,
        cleanup_support::{DetachSet, owned_ids},
        lifecycle::{
            models::{ServerModel, VolumeModel},
            records::{
                ClassifyError,
                classify_unrecorded,
                record_server_creation,
                record_unrecorded,
                unrecorded::disposition_of,
                volume_ref,
            },
        },
    },
};

/// A fresh in-memory ledger scoped to `zone`/`proj`.
pub(super) fn ledger() -> ResourceLedger {
    ResourceLedger::in_memory(AllocationScope::new("zone", "proj"))
}

/// Decodes a server model from `json`.
pub(super) fn server(json: &str) -> ServerModel {
    serde_json::from_str(json).expect("the server fixture should decode")
}

/// Decodes a volume model from `json`.
fn volume(json: &str) -> VolumeModel {
    serde_json::from_str(json).expect("the volume fixture should decode")
}

/// Plans the unrecorded resources and persists the plan.
///
/// The classifier is read-only, so tests that assert recorded state use this
/// composition of the classification read and the explicit record command.
pub(super) async fn classify_and_record(
    backend: &ScalewayBackend,
    server: &ServerModel,
    ledger: &ResourceLedger,
) -> Result<(), ClassifyError> {
    let records = classify_unrecorded(backend, server, ledger).await?;
    record_unrecorded(ledger, records)
}

/// A server whose root is at index `"0"` and a user volume at index `"1"`.
pub(super) fn server_with_two_volumes() -> ServerModel {
    server(concat!(
        r#"{"id":"srv-1","zone":"zone","project":"proj","volumes":{"#,
        r#""0":{"id":"root","volume_type":"l_ssd","zone":"zone"},"#,
        r#""1":{"id":"user","volume_type":"l_ssd","zone":"zone"}}}"#,
    ))
}

#[rstest]
#[tokio::test]
async fn a_recorded_disposition_is_not_downgraded(backend_fixture: ScalewayBackend) {
    let ledger = ledger();
    ledger
        .record(
            ResourceRef::instance_volume("root", "zone"),
            Disposition::Retained,
        )
        .expect("the in-memory ledger persists");

    classify_and_record(&backend_fixture, &server_with_two_volumes(), &ledger)
        .await
        .expect("the journal accepts records");

    assert_eq!(
        ledger
            .find(ResourceKind::InstanceVolume, "root")
            .map(|entry| entry.disposition),
        Some(Disposition::Retained)
    );
}

#[rstest]
#[tokio::test]
async fn unrecorded_dynamic_ips_are_owned_and_static_ips_borrowed(
    backend_fixture: ScalewayBackend,
) {
    let ledger = ledger();
    let server = server(concat!(
        r#"{"id":"srv-1","zone":"zone","project":"proj","public_ips":["#,
        r#"{"id":"ip-dyn","address":"10.0.0.1","dynamic":true},"#,
        r#"{"id":"ip-static","address":"10.0.0.2","dynamic":false}]}"#,
    ));

    classify_and_record(&backend_fixture, &server, &ledger)
        .await
        .expect("the journal accepts records");

    assert_eq!(
        ledger
            .find(ResourceKind::PublicIp, "ip-dyn")
            .map(|entry| entry.disposition),
        Some(Disposition::Owned)
    );
    assert_eq!(
        ledger
            .find(ResourceKind::PublicIp, "ip-static")
            .map(|entry| entry.disposition),
        Some(Disposition::Borrowed)
    );
    assert_eq!(
        ledger
            .find(ResourceKind::PublicIp, "ip-dyn")
            .map(|entry| entry.resource.ip_dynamic()),
        Some(Some(true))
    );
}

#[rstest]
#[tokio::test]
async fn a_server_creation_records_its_server_root_and_addresses(backend_fixture: ScalewayBackend) {
    let ledger = ledger();
    let server = server(concat!(
        r#"{"id":"srv-1","zone":"zone","project":"proj","#,
        r#""volumes":{"0":{"id":"root","volume_type":"sbs_volume","zone":"zone"}},"#,
        r#""public_ips":[{"id":"ip-1","address":"10.0.0.1","dynamic":true}]}"#,
    ));

    record_server_creation(&backend_fixture, &server, &ledger)
        .await
        .expect("the in-memory ledger persists");

    assert!(ledger.find(ResourceKind::Server, "srv-1").is_some());
    assert_eq!(
        ledger
            .find(ResourceKind::BlockVolume, "root")
            .map(|entry| entry.disposition),
        Some(Disposition::Owned)
    );
    assert!(ledger.find(ResourceKind::PublicIp, "ip-1").is_some());
    assert_eq!(
        ledger.reported_root_id().as_deref(),
        Some("root"),
        "the reconciled root must be recorded as create-time evidence"
    );
}

#[rstest]
#[tokio::test]
async fn a_server_creation_marks_dynamic_ips_owned_and_static_ips_borrowed(
    backend_fixture: ScalewayBackend,
) {
    let ledger = ledger();
    let server = server(concat!(
        r#"{"id":"srv-1","zone":"zone","project":"proj","public_ips":["#,
        r#"{"id":"ip-dyn","address":"10.0.0.1","dynamic":true},"#,
        r#"{"id":"ip-static","address":"10.0.0.2","dynamic":false}]}"#,
    ));

    record_server_creation(&backend_fixture, &server, &ledger)
        .await
        .expect("the in-memory ledger persists");

    assert_eq!(
        ledger
            .find(ResourceKind::PublicIp, "ip-dyn")
            .map(|entry| entry.disposition),
        Some(Disposition::Owned)
    );
    assert_eq!(
        ledger
            .find(ResourceKind::PublicIp, "ip-static")
            .map(|entry| entry.disposition),
        Some(Disposition::Borrowed)
    );
}

#[rstest]
#[tokio::test]
async fn a_server_creation_does_not_downgrade_a_recorded_address(backend_fixture: ScalewayBackend) {
    let ledger = ledger();
    ledger
        .record(
            ResourceRef::public_ip("ip-static", "zone", false),
            Disposition::Owned,
        )
        .expect("the in-memory ledger persists");
    let server = server(concat!(
        r#"{"id":"srv-1","zone":"zone","project":"proj","public_ips":["#,
        r#"{"id":"ip-static","address":"10.0.0.2","dynamic":false}]}"#,
    ));

    record_server_creation(&backend_fixture, &server, &ledger)
        .await
        .expect("the in-memory ledger persists");

    assert_eq!(
        ledger
            .find(ResourceKind::PublicIp, "ip-static")
            .map(|entry| entry.disposition),
        Some(Disposition::Owned),
        "an owned address must not become borrowed"
    );
}

/// A server attachment whose `project` is `null` decodes as absent.
///
/// The provider uses `null` for an unreported field, and a scope check still
/// rejects an explicit contradiction; only the absent form is accepted here.
#[test]
fn a_null_project_on_a_server_attachment_is_read_as_absent() {
    let server = server(concat!(
        r#"{"id":"srv-1","zone":"zone","project":"proj","volumes":{"#,
        r#""0":{"id":"root","volume_type":"l_ssd","zone":"zone","project":null}}}"#,
    ));

    let root = server
        .root_volume()
        .expect("the attachment with a null project should still decode");
    assert!(root.project.is_empty(), "{:?}", root.project);
}

#[rstest]
#[case::sbs("sbs_volume", ResourceKind::BlockVolume, StorageFamily::Block)]
#[case::local("l_ssd", ResourceKind::InstanceVolume, StorageFamily::Instance)]
fn a_volume_reference_follows_the_storage_family(
    #[case] volume_type: &str,
    #[case] kind: ResourceKind,
    #[case] family: StorageFamily,
) {
    let model = volume(&format!(
        r#"{{"id":"vol-1","volume_type":"{volume_type}"}}"#
    ));

    let reference = volume_ref(&model, "zone");

    assert_eq!(reference.kind(), kind);
    assert_eq!(reference.storage_family(), Some(family));
    assert_eq!(reference.zone(), "zone");
}

#[test]
fn the_recorded_disposition_is_returned_and_unknown_volumes_yield_none() {
    let ledger = ledger();
    ledger
        .record(
            ResourceRef::instance_volume("root", "zone"),
            Disposition::Retained,
        )
        .expect("the in-memory ledger persists");

    assert_eq!(
        disposition_of(&ledger, &volume(r#"{"id":"root"}"#), "zone"),
        Some(Disposition::Retained)
    );
    assert_eq!(
        disposition_of(&ledger, &volume(r#"{"id":"other"}"#), "zone"),
        None
    );
}

#[test]
fn a_detach_set_names_every_volume_the_run_must_preserve() {
    let ledger = ledger();
    ledger
        .record(
            ResourceRef::instance_volume("root", "zone"),
            Disposition::Owned,
        )
        .expect("the in-memory ledger persists");
    ledger
        .record(
            ResourceRef::instance_volume("cache", "zone"),
            Disposition::Retained,
        )
        .expect("the in-memory ledger persists");
    let server = server(concat!(
        r#"{"id":"srv-1","zone":"zone","volumes":{"#,
        r#""0":{"id":"root","volume_type":"l_ssd","zone":"zone"},"#,
        r#""1":{"id":"cache","volume_type":"l_ssd","zone":"zone"},"#,
        r#""2":{"id":"user","volume_type":"l_ssd","zone":"zone"}}}"#,
    ));

    let attachments = server
        .attached_volumes()
        .expect("the fixture reports its attachments");
    let detach = DetachSet::for_volumes(attachments, &ledger, "zone");

    let mut ids = detach.volume_ids.clone();
    ids.sort();
    assert_eq!(ids, vec![String::from("cache"), String::from("user")]);
    let mut attached = detach
        .attached_volumes()
        .map(|volume| volume.id.as_str())
        .collect::<Vec<_>>();
    attached.sort_unstable();
    assert_eq!(attached, vec!["cache", "user"]);
}

#[test]
fn owned_ids_selects_one_kind_and_disposition() {
    let ledger = ledger();
    ledger
        .record(ResourceRef::server("srv-1", "zone"), Disposition::Owned)
        .expect("the in-memory ledger persists");
    ledger
        .record(ResourceRef::server("srv-2", "zone"), Disposition::Borrowed)
        .expect("the in-memory ledger persists");
    ledger
        .record(
            ResourceRef::instance_volume("vol-1", "zone"),
            Disposition::Owned,
        )
        .expect("the in-memory ledger persists");

    let servers = owned_ids(&ledger, ResourceKind::Server);

    assert_eq!(servers, vec![ResourceRef::server("srv-1", "zone")]);
}
