//! Accessors on the local provider response models.
//!
//! These models exist so a partial provider payload can be decoded and read
//! with identity checks a rigid provider type cannot express. Each case hands the model
//! the shape the provider sends, including the fields it omits.

use rstest::rstest;

use crate::{
    ownership::StorageFamily,
    scaleway::{
        lifecycle::models::{BlockVolumeModel, Presence, ServerModel, VolumeModel},
        types::{Action, InstanceId, InstanceState},
    },
};

/// Decodes a server model from `json`.
fn server(json: &str) -> ServerModel {
    serde_json::from_str(json).expect("the server fixture should decode")
}

/// Decodes a volume model from `json`.
fn volume(json: &str) -> VolumeModel {
    serde_json::from_str(json).expect("the volume fixture should decode")
}

#[test]
fn snapshot_carries_identity_actions_and_address() {
    let model = server(concat!(
        r#"{"id":"srv-1","state":"running","allowed_actions":["poweron","reboot"],"#,
        r#""public_ips":[{"id":"ip-1","address":"10.0.0.1"}]}"#,
    ));

    let snapshot = model.snapshot();

    assert_eq!(snapshot.id, InstanceId::from("srv-1"));
    assert_eq!(snapshot.state, InstanceState::from("running"));
    assert_eq!(
        snapshot.allowed_actions,
        vec![Action::from("poweron"), Action::from("reboot")]
    );
    assert_eq!(snapshot.public_ip.as_deref(), Some("10.0.0.1"));
}

#[test]
fn public_ip_address_skips_entries_that_are_not_ipv4() {
    let model = server(concat!(
        r#"{"id":"srv-1","public_ips":["#,
        r#"{"id":"v6","address":"2001:db8::1"},"#,
        r#"{"id":"blank","address":"   "},"#,
        r#"{"id":"v4","address":" 10.0.0.1 "}]}"#,
    ));

    assert_eq!(model.public_ip_address().as_deref(), Some("10.0.0.1"));
}

#[test]
fn public_ip_address_falls_back_to_the_legacy_field() {
    let model = server(r#"{"id":"srv-1","public_ip":{"id":"legacy","address":"192.0.2.7"}}"#);

    assert_eq!(model.public_ip_address().as_deref(), Some("192.0.2.7"));
}

#[test]
fn ip_allocations_deduplicate_and_skip_blank_identifiers() {
    let model = server(concat!(
        r#"{"id":"srv-1","public_ips":["#,
        r#"{"id":"ip-1","address":"10.0.0.1"},"#,
        r#"{"id":"ip-1","address":"10.0.0.2"},"#,
        r#"{"id":" ","address":"10.0.0.3"}],"#,
        r#""public_ip":{"id":"ip-1","address":"10.0.0.4"}}"#,
    ));

    let allocations = model.ip_allocations();

    assert_eq!(allocations.len(), 1);
    assert_eq!(
        allocations.first().map(|allocation| allocation.id.as_str()),
        Some("ip-1")
    );
}

#[test]
fn root_volume_reads_index_zero_only() {
    let model = server(concat!(
        r#"{"id":"srv-1","volumes":{"#,
        r#""0":{"id":"root"},"1":{"id":"cache"}}}"#,
    ));

    assert_eq!(
        model.root_volume().map(|volume| volume.id.as_str()),
        Some("root")
    );
}

#[test]
fn tags_match_exactly_and_scope_tolerates_omitted_fields() {
    let model = server(r#"{"id":"srv-1","zone":"zone","project":"proj","tags":["a","b"]}"#);

    assert!(model.has_tag("a"));
    assert!(!model.has_tag("A"));
    assert!(model.is_in_zone("zone"));
    assert!(!model.is_in_zone("other"));
    assert!(model.is_in_project("proj"));
    assert!(!model.is_in_project("other"));

    let omitted = server(r#"{"id":"srv-1"}"#);
    assert!(omitted.is_in_zone("anything"));
    assert!(omitted.is_in_project("anything"));
}

#[rstest]
#[case::sbs_prefix("sbs_volume", StorageFamily::Block)]
#[case::sbs_snapshot("sbs_snapshot", StorageFamily::Block)]
#[case::basic("b_ssd", StorageFamily::Instance)]
#[case::local("l_ssd", StorageFamily::Instance)]
#[case::defaulted("", StorageFamily::Instance)]
fn volume_storage_family_follows_the_reported_type(
    #[case] volume_type: &str,
    #[case] expected: StorageFamily,
) {
    let model = volume(&format!(
        r#"{{"id":"vol-1","volume_type":"{volume_type}"}}"#
    ));

    assert_eq!(model.storage_family(), expected);
}

#[test]
fn block_volume_in_use_follows_the_provider_status() {
    let in_use: BlockVolumeModel =
        serde_json::from_str(r#"{"id":"vol-1","status":"in_use"}"#).expect("decodes");
    let available: BlockVolumeModel =
        serde_json::from_str(r#"{"id":"vol-1","status":"available"}"#).expect("decodes");

    assert!(in_use.is_in_use());
    assert!(!available.is_in_use());
}

#[test]
fn presence_reports_confirmed_absence() {
    let absent: Presence<VolumeModel> = Presence::ConfirmedAbsent;

    assert!(absent.is_absent());
}
