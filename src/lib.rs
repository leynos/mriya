#![deny(unsafe_code)]
// The macOS ACL reader in `config_store::macos_acl` and the FreeBSD ACL helper in
// `config_store::freebsd_acl` are the reviewed exceptions.

//! Core library for the Mriya remote execution tool.
//!
//! The crate exposes a backend abstraction for provisioning short‑lived
//! compute instances and a Scaleway implementation that powers the MVP
//! lifecycle (create → wait for SSH readiness → destroy).

pub mod backend;
pub mod bench;
pub mod boot_volume;
mod bootstrap;
pub mod cache_device;
pub mod cloud_init;
pub mod config;
pub mod config_store;
pub mod init;

mod config_diagnostics;
mod init_composition;
pub mod janitor;
pub mod provisioning;
pub mod readiness;
pub mod run;
pub mod scaleway;
pub mod sync;
mod teardown;
#[cfg(test)]
pub mod test_helpers;
pub mod test_support;
pub mod volume;

pub use backend::{
    Backend,
    InstanceHandle,
    InstanceNetworking,
    InstanceRequest,
    InstanceRequestBuilder,
};
pub use boot_volume::{
    BootVolumeAllocation,
    BootVolumeError,
    BootVolumeMismatch,
    BootVolumePlan,
    BootVolumeRequest,
    BootVolumeType,
    CompatibilityDefault,
    RootVolume,
};
pub use config::ScalewayConfig;
pub use config_store::{ConfigStore, ConfigStoreError};
pub use init::{
    ConfigWriter,
    ExpectedPrevious,
    FormatFailure,
    GuestFormatter,
    InitConfig,
    InitError,
    InitOrchestrator,
    InitOutcome,
    InitRequest,
    InitRequestInputs,
    VolumeConfigError,
    VolumeConfigOutcome,
    VolumeIdSource,
};
pub use init_composition::{
    InitCompositionError,
    VOLUME_ID_ENV_VAR,
    environment_volume_id,
    init_config_with_file_settings,
    load_init_config_without_cli_args,
    request_from_loaded_config,
};
pub use janitor::{
    Janitor,
    JanitorConfig,
    JanitorError,
    SweepSummary,
    TEST_RUN_ID_ENV,
    TEST_RUN_TAG_PREFIX,
};
pub use provisioning::{NoopReporter, ProvisioningReporter, StderrReporter};
pub use readiness::{AccessReadiness, AccessReadinessFailure};
pub use run::{ObservedRun, RunError, RunOrchestrator};
pub use scaleway::{ScalewayBackend, ScalewayBackendError, UnreadableCreateResponseDetails};
pub use sync::{
    CommandOutput,
    DEFAULT_REMOTE_PATH,
    DEFAULT_SSH_READINESS_INTERVAL,
    DEFAULT_SSH_READINESS_TIMEOUT,
    ProcessCommandRunner,
    RemoteCommandOutput,
    SshReadinessError,
    SshReadinessPolicy,
    SshReadinessTimeout,
    StreamingCommandRunner,
    SyncConfig,
    SyncConfigLoadError,
    SyncDestination,
    SyncError,
    Syncer,
};
pub use volume::{
    TeardownFailure,
    TeardownStage,
    VolumeBackend,
    VolumeHandle,
    VolumeRequest,
    VolumeState,
    VolumeStatus,
    VolumeTier,
};
