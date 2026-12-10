//! Unit tests for Scaleway lifecycle helpers.

use std::time::Duration;

use rstest::{fixture, rstest};

use super::{
    InstanceSnapshot,
    ResolvedBoot,
    image_model::{Image, ImageRootVolume},
};
use crate::{
    ScalewayConfig,
    backend::{InstanceHandle, InstanceRequest},
    boot_volume::{BootVolumePlan, BootVolumeRequest, ImageStorage},
    scaleway::{
        BootVolumeMismatchDetails,
        DEFAULT_SSH_PORT,
        ScalewayBackend,
        ScalewayBackendError,
        lifecycle::{
            boot_plan::{ImageFacts, Resolution, resolve_boot_volume},
            products::{
                ConstraintSizes,
                ConstraintsByType,
                ProductCapabilities,
                ProductServerType,
            },
        },
        types::{Action, InstanceId, InstanceState, Zone},
    },
};

/// Pairs a create's image and plan as `create_instance_stopped` expects them.
pub(super) fn resolved_boot(image_id: &str, plan: &BootVolumePlan) -> ResolvedBoot {
    ResolvedBoot {
        image_id: image_id.to_owned(),
        plan: *plan,
    }
}

/// Asserts the identifying tags and exactly one allocation correlation tag.
///
/// The allocation tag is generated per call, so the payload is asserted by
/// shape rather than by value.
pub(super) fn assert_tagged(tags: &[serde_json::Value], category: &str) {
    let [identity, kind, allocation] = tags else {
        panic!("expected three tags, got {tags:?}");
    };
    assert_eq!(identity.as_str(), Some("mriya"));
    assert_eq!(kind.as_str(), Some(category));
    assert!(
        allocation
            .as_str()
            .is_some_and(|tag| tag.starts_with("mriya-alloc-")),
        "the allocation tag must be recorded: {tags:?}"
    );
}

/// Builds an in-memory ledger for a test that exercises an ownership-aware
/// call.
///
/// The scope matches the request fixtures' `zone` and `proj`, so the
/// create-time scope guard and the tag reconciliation list against the same
/// provider coordinates the request targets.
pub(super) fn test_ledger() -> crate::ownership::ResourceLedger {
    crate::ownership::ResourceLedger::in_memory(crate::ownership::AllocationScope::new(
        "zone", "proj",
    ))
}

fn snapshot(
    id: impl Into<InstanceId>,
    state: impl Into<InstanceState>,
    allowed: impl IntoIterator<Item = impl Into<Action>>,
    public_ip: Option<&str>,
) -> InstanceSnapshot {
    InstanceSnapshot {
        id: id.into(),
        state: state.into(),
        allowed_actions: allowed.into_iter().map(Into::into).collect(),
        public_ip: public_ip.map(str::to_owned),
    }
}

#[derive(Copy, Clone)]
struct ImageSpec {
    id: &'static str,
    arch: &'static str,
    state: &'static str,
    creation_date: &'static str,
}

fn image(spec: ImageSpec) -> Image {
    Image {
        id: spec.id.to_owned(),
        arch: spec.arch.to_owned(),
        state: spec.state.to_owned(),
        creation_date: spec.creation_date.to_owned(),
        root_volume: ImageRootVolume {
            size: 10_000_000_000,
            volume_type: String::from("l_ssd"),
        },
    }
}

#[fixture]
fn dummy_config() -> ScalewayConfig {
    ScalewayConfig {
        access_key: None,
        secret_key: String::from("dummy"),
        default_organization_id: None,
        default_project_id: String::from("proj"),
        default_zone: String::from("zone"),
        default_instance_type: String::from("type"),
        default_image: String::from("img"),
        default_architecture: String::from("x86_64"),
        default_volume_id: None,
        boot_volume_type: None,
        boot_volume_size_gb: None,
        cloud_init_user_data: None,
        cloud_init_user_data_file: None,
    }
}

#[fixture]
fn base_request() -> InstanceRequest {
    InstanceRequest {
        image_label: "label".to_owned(),
        instance_type: "type".to_owned(),
        zone: "zone".to_owned(),
        project_id: "proj".to_owned(),
        organisation_id: None,
        architecture: "x86_64".to_owned(),
        volume_id: None,
        boot_volume: crate::boot_volume::BootVolumeRequest::default(),
        cloud_init_user_data: None,
    }
}

/// Uses short poll settings and a loopback API base to keep lifecycle tests
/// local.
///
/// The wait budget is seconds rather than milliseconds. A few milliseconds is
/// below the scheduling jitter of a loaded test runtime: a scripted rollback
/// that needs three polls could time out mid-script and surface as an
/// unconsumed HTTP reply. Tests that need an expired budget construct
/// `short_wait_backend` explicitly.
#[fixture]
fn backend_fixture() -> ScalewayBackend {
    ScalewayBackend {
        instance_api_base: String::from("http://127.0.0.1:9/instance/v1"),
        block_api_base: String::from("http://127.0.0.1:9/block/v1"),
        config: dummy_config(),
        test_run_id: None,
        ssh_port: DEFAULT_SSH_PORT,
        poll_interval: Duration::from_millis(1),
        wait_timeout: Duration::from_secs(5),
        lifecycle_sink: None,
    }
}

/// A backend whose shutdown wait performs one poll and then exceeds its
/// budget, so the timeout branch is deterministic without wall-clock slack.
#[fixture]
fn short_wait_backend(mut backend_fixture: ScalewayBackend) -> ScalewayBackend {
    backend_fixture.poll_interval = Duration::from_millis(100);
    backend_fixture.wait_timeout = Duration::from_millis(50);
    backend_fixture
}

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

/// Supplies the stable instance identity shared by lifecycle test cases.
#[fixture]
fn handle() -> InstanceHandle {
    InstanceHandle {
        id: String::from("id"),
        zone: String::from("zone"),
        boot_volume: None,
    }
}

/// Reports whether `error` is a root-volume mismatch of the `Differs` kind.
fn is_differing_mismatch(error: &ScalewayBackendError) -> bool {
    match error {
        ScalewayBackendError::BootVolumeMismatch(mismatch) => {
            matches!(**mismatch, BootVolumeMismatchDetails::Differs { .. })
        }
        _ => false,
    }
}

/// A 20–40 GB local range, for types that offer local storage.
fn local_range() -> ConstraintSizes {
    ConstraintSizes {
        min_size: 20_000_000_000,
        max_size: 40_000_000_000,
    }
}

/// A general 10–100 GB range, applied to every volume on the type.
fn general_range() -> ConstraintSizes {
    ConstraintSizes {
        min_size: 10_000_000_000,
        max_size: 100_000_000_000,
    }
}

/// Builds a catalogue entry with the chosen storage support.
fn product(
    arch: &str,
    general: ConstraintSizes,
    local: Option<ConstraintSizes>,
    block_storage: Option<bool>,
) -> ProductServerType {
    ProductServerType {
        volumes_constraint: general,
        per_volume_constraint: local.map(|sizes| ConstraintsByType { l_ssd: Some(sizes) }),
        arch: arch.to_owned(),
        end_of_service: false,
        capabilities: ProductCapabilities { block_storage },
    }
}

/// A type offering both local and Block Storage, with the standard ranges.
fn dual_product() -> ProductServerType {
    product("x86_64", general_range(), Some(local_range()), Some(true))
}

/// Image facts for an image whose root is `size_bytes` and reports
/// `volume_type`.
fn root_image(
    size_bytes: u64,
    storage: ImageStorage,
    volume_type: &'static str,
) -> ImageFacts<'static> {
    ImageFacts {
        size_bytes,
        storage,
        volume_type,
    }
}

/// A 10 GB local-only image.
fn local_image() -> ImageFacts<'static> {
    root_image(10_000_000_000, ImageStorage::new(true, false), "l_ssd")
}

/// A 10 GB Block-Storage-only image.
fn sbs_image() -> ImageFacts<'static> {
    root_image(
        10_000_000_000,
        ImageStorage::new(false, true),
        "sbs_snapshot",
    )
}

/// A 10 GB image that can back either storage type.
fn dual_image() -> ImageFacts<'static> {
    root_image(10_000_000_000, ImageStorage::new(true, true), "unified")
}

/// Resolves with the common architecture and a named instance type.
fn resolve(
    request: BootVolumeRequest,
    product: &ProductServerType,
    image: ImageFacts<'_>,
) -> Result<BootVolumePlan, ScalewayBackendError> {
    resolve_boot_volume(Resolution {
        instance_type: "DEV1-S",
        request: &request,
        product,
        image,
        requested_architecture: "x86_64",
    })
}

mod block_volumes;

mod boot_plan;

mod boot_plan_defaults;

mod cache_family;

mod cleanup_detach_verification;

mod cleanup_edge_paths;

mod cleanup_edge_volumes;

mod cleanup_failures;

mod cleanup_flow;

mod cleanup_ips_flow;

mod cleanup_reconcile;

mod cleanup_records;

mod cleanup_volumes_flow;

mod create_cleanup;

mod create_fixtures;

mod create_flow;

mod create_flow_recovery;

mod create_flow_settlement;

mod create_flow_user_data;

mod create_from_image;

mod create_power;

mod create_rollback;

mod create_shutdown;

mod create_workflow;

mod decode;
mod decode_cleanup;

mod image;

mod wait;

mod fake_api;

mod http_stub;

mod instances;

mod instances_observation;

mod instances_sbs;

mod inventory;

mod inventory_reads;

mod lifecycle_edges;

mod models_access;

mod network;

mod preflight;

mod products;

mod properties;

mod reconcile;

mod root_volume;

mod server_id_properties;

mod user_data;

mod volume_create;

mod volume_edges;

mod volume_sbs;

mod volumes;

mod volumes_detach;
