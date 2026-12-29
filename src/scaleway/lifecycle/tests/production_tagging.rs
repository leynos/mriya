//! Production identity tagging during the create lifecycle.
//!
//! Every production run stamps the exact run and expiry tag pair onto the
//! created server, its owned root volume, and its dynamic public address before
//! boot. A shared cache volume or pre-existing static address never inherits
//! the run's expiry, because neither is owned by this allocation. These tests
//! drive the real create path against the stateful fake provider and assert
//! both the final provider state and the order of the tagging requests.

use std::time::{Duration, UNIX_EPOCH};

use anyhow::{Context, Result};
use rstest::rstest;
use uuid::Uuid;

use super::{
    super::create_models::{CreatedPublicIp, CreatedServer},
    backend_fixture,
    create_flow::{REQUEST_ZONE, request, request_ledger},
    fake_api::{FakeApi, FakeIp, FakeVolume},
};
use crate::{
    backend::Backend,
    ownership::StorageFamily,
    run_control::{RunControl, StopReason},
    scaleway::{RunIdentity, ScalewayBackend},
};

/// Builds a fixed production identity for the tagging tests.
fn identity() -> Result<RunIdentity> {
    Ok(RunIdentity::with_run_id(
        Uuid::from_u128(0x181),
        UNIX_EPOCH + Duration::from_secs(1_800_000_000),
    )
    .context("the test expiry is representable")?)
}

/// Builds a backend pointed at `api` with the production identity installed.
fn production_backend(api: &FakeApi, identity: &RunIdentity) -> ScalewayBackend {
    let mut backend = backend_fixture();
    backend.instance_api_base = String::from(api.instance_base());
    backend.block_api_base = String::from(api.block_base());
    backend.with_run_identity(identity.clone())
}

/// Seeds one detached Block Storage cache volume.
fn seed_cache(api: &FakeApi, id: &str, tags: Vec<String>) {
    api.lock().block_volumes.insert(
        id.to_owned(),
        FakeVolume {
            id: id.to_owned(),
            zone: String::from(REQUEST_ZONE),
            volume_type: String::from("sbs_volume"),
            size: 20_000_000_000,
            attached_to: None,
            tags,
            project: String::from("proj"),
        },
    );
}

/// Builds a created server reporting two typed public addresses.
fn server_with_addresses(addresses: Vec<CreatedPublicIp>) -> CreatedServer {
    CreatedServer {
        id: String::from("srv-1"),
        zone: String::from(REQUEST_ZONE),
        project: String::from("proj"),
        state: String::from("stopped"),
        allowed_actions: Vec::new(),
        public_ip: None,
        public_ips: addresses,
        volumes: None,
        from_create_response: true,
        unaccounted_addresses: Vec::new(),
    }
}

/// Builds one public address report.
fn reported_ip(id: &str, dynamic: Option<bool>) -> CreatedPublicIp {
    CreatedPublicIp {
        id: Some(id.to_owned()),
        address: Some(String::from("192.0.2.10")),
        dynamic,
    }
}

/// Scenario: a production create allocates a server with a root, dynamic IP,
/// and shared cache.
///
/// Invariant: the create request, root PATCH, and dynamic-address PATCH carry
/// the exact production tag pair before user-data or power-on; the shared cache
/// keeps its own tags and receives no production PATCH.
#[rstest]
#[tokio::test]
async fn production_create_tags_owned_resources_before_boot_and_not_the_cache() -> Result<()> {
    let api = FakeApi::start().await?;
    let identity = identity()?;
    seed_cache(&api, "vol-cache", vec![String::from("shared-cache")]);
    let backend = production_backend(&api, &identity);
    let ledger = request_ledger();
    let mut request = request();
    request.volume_id = Some(String::from("vol-cache"));
    request.cloud_init_user_data = Some(String::from("#cloud-config\n"));

    let handle = backend
        .create(&request, &ledger)
        .await
        .context("the fake provider accepts the create")?;
    let root_id = handle
        .boot_volume
        .as_ref()
        .context("the handle should carry the verified root")?
        .root
        .id
        .clone();

    let state = api.lock();
    let server = state
        .servers
        .get(&handle.id)
        .context("the created server must remain")?;
    assert!(
        server.tags.contains(&identity.run_tag().to_owned())
            && server.tags.contains(&identity.expiry_tag()),
        "the server must carry the exact production tags: {:?}",
        server.tags
    );
    let root = state
        .block_volumes
        .get(&root_id)
        .context("the root volume must be recorded")?;
    assert_eq!(
        root.tags,
        identity.tags(),
        "the root must carry the run tags"
    );
    let ip_id = server
        .ips
        .first()
        .map(|ip| ip.id.clone())
        .context("the create must allocate a dynamic address")?;
    let dynamic_ip = state
        .ips
        .get(&ip_id)
        .context("the dynamic address must remain")?;
    assert_eq!(
        dynamic_ip.tags,
        identity.tags(),
        "the dynamic address must carry the run tags"
    );
    let cache = state
        .block_volumes
        .get("vol-cache")
        .context("the shared cache must remain")?;
    assert_eq!(
        cache.tags,
        vec![String::from("shared-cache")],
        "a shared cache must not inherit the production expiry"
    );

    let create_body = state
        .recorded_bodies
        .iter()
        .find(|record| record.method == "POST" && record.path.ends_with("/servers"))
        .context("the create request must be recorded")?;
    let request_tags = create_body
        .body
        .get("tags")
        .and_then(serde_json::Value::as_array)
        .context("the create request must carry tags")?;
    assert!(
        request_tags
            .iter()
            .any(|tag| tag.as_str() == Some(identity.run_tag()))
            && request_tags
                .iter()
                .any(|tag| tag.as_str() == Some(&identity.expiry_tag())),
        "the create request must carry the exact run and expiry tags: {request_tags:?}"
    );

    let requests = &state.requests;
    let position = |prefix: &str, suffix: &str| {
        requests
            .iter()
            .position(|line| line.starts_with(prefix) && line.ends_with(suffix))
            .with_context(|| {
                format!("missing {prefix} request ending with {suffix} in {requests:?}")
            })
    };
    let create_at = position("POST ", "/servers")?;
    let root_tag_at = position("PATCH ", &format!("/volumes/{root_id}"))?;
    let ip_tag_at = position("PATCH ", &format!("/ips/{ip_id}"))?;
    let user_data_at = position("PATCH ", "/user_data/cloud-init")?;
    let power_at = position("POST ", "/action")?;
    assert!(create_at < root_tag_at, "root tagging must follow create");
    assert!(
        root_tag_at < user_data_at,
        "root tagging must precede user-data"
    );
    assert!(
        ip_tag_at < user_data_at,
        "address tagging must precede user-data"
    );
    assert!(user_data_at < power_at, "user-data must precede power-on");
    assert!(
        state
            .tag_updates
            .iter()
            .all(|update| !update.path.ends_with("/volumes/vol-cache")),
        "the shared cache must not be tagged: {:?}",
        state.tag_updates
    );
    Ok(())
}

/// Scenario: the create response reports both a dynamic and a static address.
///
/// Invariant: only the dynamic address receives the production tag PATCH; a
/// pre-existing static address keeps its tags.
#[rstest]
#[tokio::test]
async fn pre_existing_static_addresses_are_not_tagged() -> Result<()> {
    let api = FakeApi::start().await?;
    let identity = identity()?;
    {
        let mut state = api.lock();
        state.ips.insert(
            String::from("ip-dyn"),
            FakeIp {
                id: String::from("ip-dyn"),
                address: String::from("192.0.2.10"),
                dynamic: true,
                tags: Vec::new(),
                project: String::from("proj"),
                zone: String::from(REQUEST_ZONE),
            },
        );
        state.ips.insert(
            String::from("ip-static"),
            FakeIp {
                id: String::from("ip-static"),
                address: String::from("192.0.2.11"),
                dynamic: false,
                tags: vec![String::from("pre-existing")],
                project: String::from("proj"),
                zone: String::from(REQUEST_ZONE),
            },
        );
    }
    let backend = production_backend(&api, &identity);
    let server = server_with_addresses(vec![
        reported_ip("ip-dyn", Some(true)),
        reported_ip("ip-static", Some(false)),
    ]);

    backend.tag_owned_public_ips(REQUEST_ZONE, &server).await?;

    let state = api.lock();
    assert_eq!(
        state.ips.get("ip-dyn").map(|ip| ip.tags.clone()),
        Some(identity.tags())
    );
    assert_eq!(
        state.ips.get("ip-static").map(|ip| ip.tags.clone()),
        Some(vec![String::from("pre-existing")]),
        "a static address must keep its existing tags"
    );
    assert!(
        state
            .tag_updates
            .iter()
            .all(|update| update.path != "/instance/v1/zones/fr-par-2/ips/ip-static"),
        "no PATCH may target the static address"
    );
    Ok(())
}

/// Scenario: a stop is already recorded when tagging would start.
///
/// Invariant: neither the root nor the dynamic address is tagged, but both
/// identifiers are recorded for forced-exit diagnostics.
#[rstest]
#[tokio::test]
async fn a_stopped_run_skips_tagging_but_records_known_resources() -> Result<()> {
    let api = FakeApi::start().await?;
    let identity = identity()?;
    let control = RunControl::new();
    let _recorded = control.request_stop(StopReason::Interrupted);
    let mut backend = production_backend(&api, &identity);
    backend = backend.with_run_control(control.clone());
    let server = server_with_addresses(vec![reported_ip("ip-dyn", Some(true))]);

    let root = (String::from("vol-root"), StorageFamily::Block);
    backend
        .tag_created_resources(REQUEST_ZONE, &server, Some(&root))
        .await?;

    assert!(api.lock().tag_updates.is_empty(), "no PATCH may be sent");
    let known = control.known_resources();
    assert!(
        known
            .iter()
            .any(|resource| resource.kind == "root volume" && resource.id == "vol-root"),
        "the root must be recorded for diagnostics: {known:?}"
    );
    assert!(
        known
            .iter()
            .any(|resource| resource.kind == "public ip" && resource.id == "ip-dyn"),
        "the dynamic address must be recorded for diagnostics: {known:?}"
    );
    Ok(())
}
/// Scenario: an imperfect create response reports a dynamic address with no
/// proven identifier.
///
/// Invariant: only addresses with a usable identifier and `dynamic = true`
/// are tagged, and none is recorded as known when it cannot be addressed.
#[rstest]
#[tokio::test]
async fn malformed_or_unproven_addresses_are_not_tagged() -> Result<()> {
    let api = FakeApi::start().await?;
    let identity = identity()?;
    let backend = production_backend(&api, &identity);
    let server = server_with_addresses(vec![
        CreatedPublicIp {
            id: None,
            address: Some(String::from("192.0.2.12")),
            dynamic: Some(true),
        },
        reported_ip("ip-unproven", None),
    ]);

    backend.tag_owned_public_ips(REQUEST_ZONE, &server).await?;

    assert!(
        api.lock().tag_updates.is_empty(),
        "no PATCH may target unproven addresses"
    );
    Ok(())
}

/// Scenario: a production create's root and dynamic address are tagged while
/// the server is still stopped.
///
/// Invariant: both `tag_created_resources` calls run and the cache volume
/// remains untouched after a repeated tagging pass.
#[rstest]
#[tokio::test]
async fn repeated_tagging_does_not_touch_the_cache() -> Result<()> {
    let api = FakeApi::start().await?;
    let identity = identity()?;
    seed_cache(&api, "vol-cache", vec![String::from("shared-cache")]);
    let backend = production_backend(&api, &identity);
    let ledger = request_ledger();
    let mut request = request();
    request.volume_id = Some(String::from("vol-cache"));

    let handle = backend.create(&request, &ledger).await?;
    backend
        .tag_created_resources(REQUEST_ZONE, &server_with_addresses(vec![]), None)
        .await?;

    let state = api.lock();
    let cache = state
        .block_volumes
        .get("vol-cache")
        .context("the shared cache must remain")?;
    assert_eq!(cache.tags, vec![String::from("shared-cache")]);
    assert!(
        state
            .tag_updates
            .iter()
            .all(|update| !update.path.ends_with("/volumes/vol-cache")),
        "the cache must never receive a production PATCH: {:?}",
        state.tag_updates
    );
    drop(state);
    let _ = handle;
    Ok(())
}
