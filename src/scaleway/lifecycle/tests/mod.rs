//! Unit tests for Scaleway lifecycle helpers.

use rstest::rstest;

use super::InstanceSnapshot;
use crate::scaleway::{
    ScalewayBackend,
    ScalewayBackendError,
    types::{Action, Zone},
};

mod fixtures;

pub(super) use fixtures::*;

#[rstest]
#[tokio::test]
async fn power_on_if_needed_returns_ok_for_running(backend_fixture: ScalewayBackend) {
    let snap = snapshot("id", "running", [Action::from("poweron")], Some("1.1.1.1"));
    let zone = Zone::from("zone");
    let result = backend_fixture.power_on_if_needed(&zone, &snap).await;
    assert!(
        result.is_ok(),
        "expected Ok for running instance snapshot, got {result:?}"
    );
}

// Exact poweron matching kills the equality-mutant survivor tracked in #58.
/// Rejects stopped snapshots unless `poweron` is an allowed action.
#[rstest]
#[case::no_actions(Vec::<Action>::new())]
#[case::unrelated_action(vec![Action::from("reboot")])]
#[tokio::test]
async fn power_on_if_needed_errors_when_not_allowed(
    backend_fixture: ScalewayBackend,
    #[case] allowed: Vec<Action>,
) {
    let snap = snapshot("id", "stopped", allowed, None);
    let result = backend_fixture
        .power_on_if_needed(&Zone::from("zone"), &snap)
        .await;
    assert!(
        matches!(result, Err(ScalewayBackendError::PowerOnNotAllowed { .. })),
        "expected PowerOnNotAllowed error, got {result:?}"
    );
}

mod block_volumes;

mod boot_plan_defaults;

mod cache_family;

mod cancelled_create;

mod cleanup_ambiguous_attachment;

mod cleanup_detach_verification;

mod cleanup_edge_paths;

mod cleanup_edge_volumes;

mod cleanup_failures;

mod cleanup_flow;

mod cleanup_ips_flow;

mod boundary_http;

mod boundary_cleanup;

mod boundary_errors;

mod boundary_patch_errors;

mod boundary_paths;

mod boundary_properties;

mod boundary_read_errors;

mod boundary_safety;

mod boundary_timeouts;

mod boot_plan;

mod cleanup_record_family;

mod cleanup_records;
mod unrecorded_plan;

mod cleanup_root_evidence;
mod cleanup_root_flow;
mod cleanup_root_presence;
mod cleanup_root_resolution;
mod cleanup_root_tag;

mod reconcile_stopped;

mod reconcile_stopped_identity;

mod records_persist;
mod records_persist_duplicates;
mod records_persist_unaccounted;

mod cleanup_refresh_records;

mod cleanup_sbs;

mod cleanup_protection;

mod cleanup_reconcile;

mod cleanup_reconcile_volume;

mod cleanup_volumes_flow;

mod create_cleanup;

mod create_decoded_addresses;
mod create_duplicate_addresses;

mod create_guard_only_journal;

mod create_legacy_contradiction;

mod create_fixtures;

mod create_failure_ips;

mod create_flow;

mod create_flow_journal;

mod create_flow_observed;
mod create_flow_probe;

mod create_flow_recovery;

mod create_flow_settlement;
mod create_reconcile_root;
mod create_recovery_ips;
mod create_recovery_replay;

mod create_root_cancel;

mod create_stop_boot;

mod production_tagging;
mod production_tagging_edges;

mod create_unproven;

mod create_flow_user_data;

mod create_from_image;

mod create_power;

mod create_rollback;

mod create_shutdown;

mod create_workflow;

mod decode;
mod decode_cleanup;
mod expiry_sweep;
mod expiry_sweep_conflict;
mod expiry_sweep_delete;
mod expiry_sweep_fresh;
mod expiry_sweep_fresh_failures;
mod expiry_sweep_fresh_owned;

mod expiry_sweep_fresh_reads;
mod expiry_sweep_pre_tagged;
mod expiry_sweep_support;

mod image;

mod wait;
mod wait_controlled;
mod wait_timeout_stop;

mod work_deadline_tests;

mod fake_api;

mod http_reply;

mod http_request;

mod http_runner;

mod http_stub;

mod instances;

mod instances_observation;

mod instances_sbs;

mod inventory;

mod inventory_reads;

mod late_cache_attach;

mod lifecycle_edges;

mod lifecycle_faults;

mod models_access;

mod network;

mod preflight;

mod products;

mod properties;

mod reconcile;

mod reconcile_deadline;

mod root_volume;

mod root_volume_support;

mod server_id_properties;

mod user_data;

mod volume_create;

mod volume_timeout;

mod volume_edges;

mod volume_edges_block_storage;

mod volume_sbs;

mod volumes;

mod volumes_detach;
