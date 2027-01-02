//! Core library for the Mriya remote execution tool.
//!
//! The crate exposes a backend abstraction for provisioning short‑lived
//! compute instances and a Scaleway implementation that powers the MVP
//! lifecycle (create → wait for SSH readiness → destroy).

#![cfg_attr(target_os = "linux", feature(linux_pidfd))]

pub mod backend;
pub mod bench;
pub mod boot_volume;
mod bootstrap;
pub mod cancel;
pub mod cleanup;
pub mod cloud_init;
pub mod config;
pub mod config_store;
pub mod init;
pub mod ownership;
pub mod presentation;
pub mod recovery;

mod config_diagnostics;
mod init_composition;
pub mod janitor;
mod provisioned;
pub mod provisioning;
pub mod readiness;
pub mod run;
pub mod scaleway;
pub mod ssh_access;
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
    ProjectKeyStatus,
    ProjectKeyUnknownCause,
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
pub use cancel::{CancelHandle, Cancellation, Signal, until_cancelled};
pub use cleanup::{CleanupFailure, CleanupReport, ResidualResource};
pub use config::ScalewayConfig;
pub use config_store::{ConfigStore, ConfigStoreError, ConfigWriter};
pub use init::{
    ConfigLocation,
    InitCancelState,
    InitCancellation,
    InitConfig,
    InitError,
    InitErrorKind,
    InitNote,
    InitOrchestrator,
    InitOutcome,
    InitRequest,
    InitRequestInputs,
    InitWarning,
    VolumeIdSource,
};
pub use init_composition::{
    InitCompositionError,
    VOLUME_ID_ENV_VAR,
    environment_volume_id,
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
pub use ownership::{
    AllocationScope,
    AllocationTag,
    ClearOutcome,
    Disposition,
    LedgerEntry,
    LedgerSink,
    ResourceKind,
    ResourceLedger,
    ResourceRef,
    StorageFamily,
};
pub use provisioning::{NoopReporter, ProvisioningReporter, StderrReporter};
pub use readiness::{AccessReadiness, AccessReadinessFailure};
pub use recovery::{JournalError, JournalRecord, JournalStore, RecoveryJournal};
pub use run::{
    ObservedRun,
    RunCancellation,
    RunCleanupFailure,
    RunError,
    RunOrchestrator,
    RunOutcome,
    RunWarning,
};
pub use scaleway::{
    ResourceInventory,
    ScalewayBackend,
    ScalewayBackendError,
    UnreadableCreateResponseDetails,
};
pub use ssh_access::{
    EphemeralKey,
    KeyAccounts,
    PreparedAccess,
    SshAccessError,
    SshAccessMode,
    SshAccessRefusal,
};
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
pub use volume::{DeviceRef, VolumeBackend, VolumeHandle, VolumeRequest};
