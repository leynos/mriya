//! Shared fixtures for init BDD scenarios.
//!
//! This module supplies the scripted init backend, request and environment
//! fixtures shared by the init BDD steps. Keeping them here lets every
//! scenario assert on consistent reported results and config-store writes.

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
        outcome: None,
    })
}
