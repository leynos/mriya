//! Shared fixtures for init BDD scenarios.

use mriya::{
    AccessReadiness,
    InitRequest,
    InstanceRequestBuilder,
    VolumeRequest,
    sync::{SyncConfig, SyncError},
    test_support::ScriptedRunner,
};
use rstest::fixture;
use thiserror::Error;

use super::{memory_config_store::MemoryConfigStore, test_doubles::ScriptedVolumeBackend};
use crate::{
    size_constants::BYTES_PER_GB,
    ssh_access_support::fixture_home,
    sync_config::sync_config,
    test_constants::DEFAULT_INSTANCE_TYPE,
};

#[derive(Clone, Debug)]
pub struct InitContext {
    pub backend: ScriptedVolumeBackend,
    pub runner: ScriptedRunner,
    pub sync_config: SyncConfig,
    pub request: InitRequest,
    pub config_store: MemoryConfigStore,
    /// Readiness budget override for the authenticated SSH gate.
    pub access_readiness: Option<AccessReadiness>,
    /// Whether this scenario injects an ephemeral key-generation failure.
    pub key_generation_fails: bool,
    /// Path of a prepared ephemeral private key, when one was generated.
    ///
    /// The preparation step records it before closing the guard so a scenario
    /// can assert the directory was removed after teardown.
    pub ephemeral_key_path: Option<String>,
    /// Temporary home whose `.ssh/id_ed25519` backs the fixture identity.
    pub identity_home: String,
    pub(crate) identity_home_tmp: std::sync::Arc<tempfile::TempDir>,
    /// Synchronized workspace outside which the ephemeral key directory must
    /// be created, mirroring the CLI's working directory.
    pub workspace: camino::Utf8PathBuf,
    pub(crate) workspace_tmp: std::sync::Arc<tempfile::TempDir>,
    pub outcome: Option<InitResult>,
}

/// Builds an in-memory ledger scoped to the request's volume.
pub fn ledger_for(request: &mriya::InitRequest) -> mriya::ResourceLedger {
    mriya::ResourceLedger::in_memory(mriya::AllocationScope::new(
        request.volume.zone.clone(),
        request.volume.project_id.clone(),
    ))
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum InitFailureKind {
    SshAccess,
    Volume,
    Provision,
    Wait,
    SshReadiness,
    Format,
    Cleanup,
    Config,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct InitFailure {
    pub kind: InitFailureKind,
    pub message: String,
}

#[derive(Clone, Debug)]
pub enum InitResult {
    Success,
    Failure(InitFailure),
}

#[derive(Clone, Debug, Error)]
pub enum InitTestError {
    #[error(transparent)]
    Sync(#[from] SyncError),
    #[error("invalid init fixture: {0}")]
    Fixture(String),
}

pub type InitContextResult = Result<InitContext, InitTestError>;

#[mriya_test_macros::allow_fixture_expansion_lints]
#[fixture]
pub fn init_context_result() -> InitContextResult { build_init_context() }

pub fn build_init_context() -> Result<InitContext, InitTestError> {
    let sync_config = sync_config();

    let instance_request = InstanceRequestBuilder::new()
        .image_label("ubuntu")
        .instance_type(DEFAULT_INSTANCE_TYPE)
        .zone("fr-par-1")
        .project_id("project")
        .architecture("x86_64")
        .build()
        .map_err(|err| InitTestError::Fixture(format!("instance request: {err}")))?;

    let volume = VolumeRequest::new("mriya-test-cache", 10 * BYTES_PER_GB, "fr-par-1", "project");

    let (identity_home_tmp, identity_home) = fixture_home().map_err(InitTestError::Fixture)?;
    let workspace_tmp = tempfile::TempDir::new()
        .map_err(|err| InitTestError::Fixture(format!("workspace tempdir: {err}")))?;
    let workspace = camino::Utf8PathBuf::from_path_buf(workspace_tmp.path().to_path_buf())
        .map_err(|path| {
            InitTestError::Fixture(format!("workspace path is not UTF-8: {}", path.display()))
        })?;
    let runner = ScriptedRunner::new();
    // The authenticated readiness gate runs before the format command, so its
    // successful probe is always the first scripted response.
    runner.push_success();

    Ok(InitContext {
        backend: ScriptedVolumeBackend::new(),
        runner,
        sync_config,
        request: InitRequest::new(volume, instance_request, false, mriya::VolumeIdSource::None),
        config_store: MemoryConfigStore::new(),
        access_readiness: None,
        key_generation_fails: false,
        ephemeral_key_path: None,
        identity_home,
        identity_home_tmp,
        workspace,
        workspace_tmp: std::sync::Arc::new(workspace_tmp),
        outcome: None,
    })
}
