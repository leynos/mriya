//! Shared setup for the production expiry sweep tests.
//!
//! A fake provider and a backend pointed at it, plus builders that seed an
//! expired run with its server, volumes, and dynamic address.

use std::{
    collections::BTreeMap,
    time::{Duration, UNIX_EPOCH},
};

use anyhow::Result;
use uuid::Uuid;

use super::{
    backend_fixture,
    fake_api::{FakeApi, FakeIp, FakeServer, FakeVolume},
};
use crate::scaleway::{ExpirySweepScope, RunIdentity, ScalewayBackend};

/// Standard observation time well after the test expiry and grace.
pub(super) const NOW: u64 = 2_000;

/// A fake provider and a backend pointed at it.
pub(super) struct Harness {
    /// Stateful provider.
    pub(super) api: FakeApi,
    /// Backend under test.
    pub(super) backend: ScalewayBackend,
}

impl Harness {
    /// Starts the fake and wires the backend to its bases.
    pub(super) async fn new() -> Result<Self> {
        let api = FakeApi::start().await?;
        let mut backend = backend_fixture();
        backend.instance_api_base = String::from(api.instance_base());
        backend.block_api_base = String::from(api.block_base());
        Ok(Self { api, backend })
    }
}

/// Builds an identity that expires at `expires_at` seconds.
///
/// # Errors
///
/// Returns the identity error when the test expiry cannot be represented.
pub(super) fn identity_at(
    seed: u128,
    expires_at: u64,
) -> std::result::Result<RunIdentity, crate::scaleway::RunIdentityError> {
    RunIdentity::with_run_id(
        Uuid::from_u128(seed),
        UNIX_EPOCH + Duration::from_secs(expires_at),
    )
}

/// Scope covering the fake's project and zone.
pub(super) fn scope() -> ExpirySweepScope {
    ExpirySweepScope {
        project_id: String::from("proj"),
        zones: vec![String::from("zone")],
    }
}

/// A volume spec used by the sweep tests.
#[derive(Clone, Copy)]
pub(super) struct VolumeSpec<'a> {
    /// Volume identifier.
    pub(super) id: &'a str,
    /// Provider volume type.
    pub(super) volume_type: &'a str,
    /// Server the volume is attached to.
    pub(super) server: &'a str,
    /// Project owning the volume.
    pub(super) project: &'a str,
}

/// Builds a volume owned by `project` in zone `zone`.
pub(super) fn volume(spec: VolumeSpec<'_>, tags: Vec<String>) -> FakeVolume {
    FakeVolume {
        id: spec.id.to_owned(),
        zone: String::from("zone"),
        volume_type: spec.volume_type.to_owned(),
        size: 20_000_000_000,
        attached_to: Some(spec.server.to_owned()),
        tags,
        project: spec.project.to_owned(),
    }
}

/// Builds a dynamic address owned by `project` in zone `zone`.
pub(super) fn address(id: &str, project: &str, tags: Vec<String>) -> FakeIp {
    FakeIp {
        id: id.to_owned(),
        address: String::from("192.0.2.10"),
        dynamic: true,
        tags,
        project: project.to_owned(),
        zone: String::from("zone"),
    }
}

/// One seeded production server.
pub(super) struct SeedRun<'a> {
    /// Server identifier.
    pub(super) server_id: &'a str,
    /// Project the server belongs to.
    pub(super) project: &'a str,
    /// Provider server state.
    pub(super) state: &'a str,
    /// Server tags.
    pub(super) tags: Vec<String>,
    /// Whether to attach a persistent cache volume.
    pub(super) with_cache: bool,
}

/// Seeds one expired production server with a root, cache, and dynamic IP.
pub(super) fn seed_run(api: &FakeApi, run: SeedRun<'_>) {
    let SeedRun {
        server_id,
        project,
        state,
        tags,
        with_cache,
    } = run;
    let root_id = format!("{server_id}-root");
    let root = volume(
        VolumeSpec {
            id: &root_id,
            volume_type: "l_ssd",
            server: server_id,
            project,
        },
        Vec::new(),
    );
    let cache_id = format!("{server_id}-cache");
    let mut cache = volume(
        VolumeSpec {
            id: &cache_id,
            volume_type: "l_ssd",
            server: server_id,
            project,
        },
        Vec::new(),
    );
    cache.tags = Vec::new();
    let ip = address(&format!("{server_id}-ip"), project, Vec::new());
    let mut volumes = BTreeMap::from([(String::from("0"), root.clone())]);
    if with_cache {
        volumes.insert(String::from("1"), cache.clone());
    }
    let mut locked = api.lock();
    locked.instance_volumes.insert(root.id.clone(), root);
    if with_cache {
        locked.instance_volumes.insert(cache.id.clone(), cache);
    }
    locked.ips.insert(ip.id.clone(), ip.clone());
    locked.servers.insert(
        server_id.to_owned(),
        FakeServer {
            id: server_id.to_owned(),
            zone: String::from("zone"),
            project: project.to_owned(),
            state: state.to_owned(),
            tags,
            volumes,
            ips: vec![ip],
        },
    );
}
