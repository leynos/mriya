//! Shared fixtures for run BDD scenarios.

use std::{
    sync::{Arc, Mutex},
    time::Duration,
};

use camino::Utf8PathBuf;
use mriya::{
    AccessReadiness,
    InstanceRequest,
    InstanceRequestBuilder,
    sync::{RemoteCommandOutput, SyncConfig, SyncError},
    test_support::ScriptedRunner,
};
use rstest::fixture;
use tempfile::TempDir;
use thiserror::Error;

use super::test_doubles::ScriptedBackend;
use crate::{sync_config::sync_config, test_constants::DEFAULT_INSTANCE_TYPE};

#[derive(Clone, Debug)]
pub struct RunContext {
    pub backend: ScriptedBackend,
    pub runner: ScriptedRunner,
    pub sync_config: SyncConfig,
    pub request: InstanceRequest,
    pub source: Utf8PathBuf,
    pub cloud_init_poll_interval_override: Option<Duration>,
    pub cloud_init_wait_timeout_override: Option<Duration>,
    /// Readiness budget override for the authenticated SSH gate.
    pub access_readiness: Option<AccessReadiness>,
    pub outcome: Option<RunResult>,
    /// Shared ordering log for runner calls and backend lifecycle events.
    pub event_log: Arc<Mutex<Vec<String>>>,
    /// The command the scenario asked the orchestrator to run remotely.
    ///
    /// Steps assert against this instead of matching a literal, so a scenario
    /// that changes its command cannot keep passing on a stale text search.
    pub requested_command: Option<String>,
    /// Set when a scenario scripts a cache-directory creation failure, so the
    /// later response queue skips the work that failure prevents.
    pub cache_directory_creation_failed: bool,
    pub(crate) source_tmp: std::sync::Arc<TempDir>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RunFailureKind {
    Provision,
    Wait,
    SshReadiness,
    Provisioning,
    ProvisioningTimeout,
    Sync,
    CacheMount,
    Remote,
    Unmount,
    Teardown,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RunFailure {
    pub kind: RunFailureKind,
    pub message: String,
    /// The remote exit status a teardown failure preserved, when there was one.
    pub exit_code: Option<i32>,
}

#[derive(Clone, Debug)]
pub enum RunResult {
    Success(RemoteCommandOutput),
    Failure(RunFailure),
}

#[derive(Clone, Debug, Error)]
pub enum RunTestError {
    #[error(transparent)]
    Sync(#[from] SyncError),
    #[error("failed to create workspace: {0}")]
    Workspace(String),
}

pub type RunContextResult = Result<RunContext, RunTestError>;

#[mriya_test_macros::allow_fixture_expansion_lints]
#[fixture]
pub fn run_context_result() -> RunContextResult { build_run_context() }

pub fn build_run_context() -> RunContextResult {
    let tmp_dir =
        TempDir::new().map_err(|err| RunTestError::Workspace(format!("tempdir: {err}")))?;
    let source = Utf8PathBuf::from_path_buf(tmp_dir.path().to_path_buf()).map_err(|path| {
        RunTestError::Workspace(format!("non-utf8 tempdir path: {}", path.display()))
    })?;

    let event_log = Arc::new(Mutex::new(Vec::new()));
    let runner = ScriptedRunner::with_event_log(Arc::clone(&event_log));
    // The authenticated readiness gate runs before every scenario's own remote
    // work, so its successful probe is always the first scripted response.
    runner.push_success();
    Ok(RunContext {
        backend: ScriptedBackend::with_event_log(Arc::clone(&event_log)),
        runner,
        sync_config: sync_config(),
        request: request()?,
        source,
        cloud_init_poll_interval_override: None,
        cloud_init_wait_timeout_override: None,
        access_readiness: None,
        outcome: None,
        event_log,
        requested_command: None,
        cache_directory_creation_failed: false,
        source_tmp: std::sync::Arc::new(tmp_dir),
    })
}

pub fn request() -> Result<InstanceRequest, RunTestError> {
    InstanceRequestBuilder::new()
        .image_label("ubuntu")
        .instance_type(DEFAULT_INSTANCE_TYPE)
        .zone("fr-par-1")
        .project_id("project")
        .architecture("x86_64")
        .build()
        .map_err(|err| RunTestError::Workspace(format!("instance request: {err}")))
}
