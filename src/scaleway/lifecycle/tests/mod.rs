//! Unit tests for Scaleway lifecycle helpers.

use std::{collections::HashMap, time::Duration};

use rstest::{fixture, rstest};
use scaleway_rs::{ScalewayApi, ScalewayImage};

use super::InstanceSnapshot;
use crate::{
    ScalewayConfig,
    backend::{InstanceHandle, InstanceRequest},
    ownership::{AllocationScope, ResourceLedger},
    scaleway::{
        DEFAULT_SSH_PORT,
        ScalewayBackend,
        ScalewayBackendError,
        types::{Action, InstanceId, InstanceState, Zone},
    },
};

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

fn image(spec: ImageSpec) -> ScalewayImage {
    ScalewayImage {
        id: spec.id.to_owned(),
        name: String::new(),
        arch: spec.arch.to_owned(),
        creation_date: spec.creation_date.to_owned(),
        modification_date: String::new(),
        from_server: None,
        organization: String::new(),
        public: true,
        state: spec.state.to_owned(),
        project: String::new(),
        tags: vec![],
        zone: String::new(),
        root_volume: scaleway_rs::ScalewayImageRootVolume {
            id: String::new(),
            name: String::new(),
            size: 0,
            volume_type: String::new(),
        },
        default_bootscript: None,
        extra_volumes: scaleway_rs::ScalewayImageExtraVolumes {
            volumes: HashMap::new(),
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
        cloud_init_user_data: None,
    }
}

/// Uses short poll settings and a loopback API base to keep lifecycle tests
/// local.
#[fixture]
fn backend_fixture() -> ScalewayBackend {
    ScalewayBackend {
        api: ScalewayApi::new("dummy"),
        instance_api_base: String::from("http://127.0.0.1:9/instance/v1"),
        block_api_base: String::from("http://127.0.0.1:9/block/v1"),
        config: dummy_config(),
        test_run_id: None,
        ssh_port: DEFAULT_SSH_PORT,
        poll_interval: Duration::from_millis(1),
        wait_timeout: Duration::from_millis(50),
        image_id_override: Some(String::from("img-test")),
    }
}

/// Builds an in-memory ledger scoped to the fixture zone and project.
fn ledger() -> ResourceLedger { ResourceLedger::in_memory(AllocationScope::new("zone", "proj")) }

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
    }
}

#[test]
fn default_request_uses_the_backend_configuration() {
    let request = backend_fixture()
        .default_request()
        .expect("the fixture configuration must build a request");

    assert_eq!(request.zone, "zone");
    assert_eq!(request.project_id, "proj");
    assert_eq!(request.instance_type, "type");
    assert_eq!(request.image_label, "img");
}

mod block_volumes;
mod cleanup;
mod cleanup_extra;
mod fake_api;
mod image;
mod wait;

mod http_stub;
mod instances;
mod inventory;
mod network;
mod properties;
mod reconcile;
mod volume_create;
mod volumes;
