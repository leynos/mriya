//! Shared fixtures for the command seam tests.
//!
//! The loader, clocks, run-identifier source and command builders are used by
//! both the seam workflow tests and the monotonic stop tests, so they live in
//! one module rather than being duplicated.

use std::sync::Arc;

use camino::Utf8PathBuf;
use mriya::{
    Cancellation,
    MonotonicClock,
    ScalewayConfig,
    SyncConfig,
    provenance::{Clock, ClockError, RunIdSource},
};

use super::CliSeams;
use crate::{
    CliError,
    cli::{CompareCommand, OrderedArm, RunCommand, RunOverrides},
    commands::seams::ConfigLoader,
};

/// A fixed wall clock used by every seam test.
pub(super) struct FixedClock;

impl Clock for FixedClock {
    fn now_rfc3339(&self) -> String { String::from("2026-03-04T05:06:07Z") }

    fn now_unix_seconds(&self) -> Result<u64, ClockError> { Ok(1_700_000_000) }
}

/// A run-identifier source returning one fixed value.
pub(super) struct FixedRunIds;

impl RunIdSource for FixedRunIds {
    fn next_run_id(&self) -> String { String::from("run-fixed") }
}

/// A monotonic clock fixed at one instant.
#[derive(Debug)]
pub(super) struct FixedMonotonicClock;

impl MonotonicClock for FixedMonotonicClock {
    fn now(&self) -> std::time::Instant { std::time::Instant::now() }
}

/// A configuration loader whose three answers are fixed by the test.
pub(super) struct FixedLoader {
    /// What the Scaleway configuration load returns.
    pub(super) scaleway: Result<ScalewayConfig, &'static str>,
    /// What the sync configuration load returns.
    pub(super) sync: Result<SyncConfig, &'static str>,
    /// What the working-directory lookup returns.
    pub(super) directory: Result<Utf8PathBuf, &'static str>,
}

impl ConfigLoader for FixedLoader {
    fn scaleway(&self) -> Result<ScalewayConfig, CliError> {
        self.scaleway
            .clone()
            .map_err(|message| CliError::Config(String::from(message)))
    }

    fn sync(&self) -> Result<SyncConfig, CliError> {
        self.sync
            .clone()
            .map_err(|message| CliError::Config(String::from(message)))
    }

    fn current_directory(&self) -> Result<Utf8PathBuf, CliError> {
        self.directory
            .clone()
            .map_err(|message| CliError::Config(String::from(message)))
    }
}

/// A Scaleway configuration that builds a request without reading the
/// environment for cloud-init.
pub(super) fn scaleway_config() -> ScalewayConfig {
    ScalewayConfig {
        access_key: None,
        secret_key: String::from("dummy-secret"),
        default_organization_id: None,
        default_project_id: String::from("11111111-2222-3333-4444-555555555555"),
        default_zone: String::from("fr-par-1"),
        default_instance_type: String::from("DEV1-S"),
        default_image: String::from("Ubuntu 24.04 Noble Numbat"),
        default_architecture: String::from("x86_64"),
        default_volume_id: None,
        boot_volume_type: None,
        boot_volume_size_gb: None,
        cloud_init_user_data: None,
        cloud_init_user_data_file: None,
        max_lifetime_minutes: 120,
    }
}

/// A valid sync configuration with no cache routing.
pub(super) fn sync_config() -> SyncConfig {
    SyncConfig {
        rsync_bin: String::from("rsync"),
        ssh_bin: String::from("ssh"),
        ssh_user: String::from("ubuntu"),
        remote_path: String::from("/remote/path"),
        ssh_batch_mode: true,
        ssh_strict_host_key_checking: false,
        ssh_known_hosts_file: String::from("/dev/null"),
        ssh_identity_file: None,
        volume_mount_path: String::from("/mriya"),
        route_build_caches: false,
        create_cache_directories: false,
    }
}

/// An environment that fails the test on any read.
pub(super) fn strict_env() -> Arc<dyn mockable::Env> {
    let mut env = mockable::MockEnv::new();
    env.expect_string()
        .returning(|key| panic!("unexpected environment read: {key}"));
    env.expect_raw()
        .returning(|key| panic!("unexpected environment read: {key}"));
    env.expect_all()
        .returning(|| panic!("unexpected environment read: all"));
    Arc::new(env)
}

/// An environment that answers only `MRIYA_TEST_RUN_ID` as absent, failing on
/// any other read.
pub(super) fn request_env() -> Arc<dyn mockable::Env> {
    let mut env = mockable::MockEnv::new();
    env.expect_string().returning(|key| match key {
        mriya::TEST_RUN_ID_ENV => None,
        other => panic!("unexpected environment read: {other}"),
    });
    Arc::new(env)
}

/// Builds seams with the fixed clock, run identifier and loader.
pub(super) fn seams_with_env(loader: &FixedLoader, env: Arc<dyn mockable::Env>) -> CliSeams<'_> {
    CliSeams {
        env,
        clock: &FixedClock,
        run_ids: &FixedRunIds,
        monotonic: Arc::new(FixedMonotonicClock),
        signals: Cancellation::new(),
        config: loader,
    }
}

/// A run command with an optional manifest and the supplied remote command.
pub(super) fn run_command(manifest: Option<&str>, command: Vec<&str>) -> RunCommand {
    RunCommand {
        overrides: RunOverrides {
            instance_type: None,
            image: None,
            cloud_init: None,
            cloud_init_file: None,
            max_lifetime_minutes: None,
        },
        manifest: manifest.map(str::to_owned),
        command: command.into_iter().map(str::to_owned).collect(),
    }
}

/// A compare command with two working-tree arms and the supplied command.
pub(super) fn compare_command(manifest: &str, command: Vec<&str>) -> CompareCommand {
    CompareCommand {
        overrides: RunOverrides {
            instance_type: None,
            image: None,
            cloud_init: None,
            cloud_init_file: None,
            max_lifetime_minutes: None,
        },
        refs: Vec::new(),
        sources: vec![
            OrderedArm::at(1, "baseline=."),
            OrderedArm::at(2, "candidate=."),
        ],
        repo: String::from("."),
        pairs: 5,
        manifest: manifest.to_owned(),
        command: command.into_iter().map(str::to_owned).collect(),
    }
}

/// Reads a manifest through a capability handle.
pub(super) fn read_manifest(path: &camino::Utf8Path) -> mriya::RunManifest {
    let parent = path.parent().expect("the manifest has a parent");
    let name = path.file_name().expect("the manifest has a file name");
    let directory = cap_std::fs_utf8::Dir::open_ambient_dir(parent, cap_std::ambient_authority())
        .expect("the manifest directory should open");
    let text = directory
        .read_to_string(name)
        .expect("the manifest should be written");
    serde_json::from_str(&text).expect("the manifest should parse")
}
