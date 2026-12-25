//! Core library for the Mriya remote execution tool.
//!
//! The crate exposes a backend abstraction for provisioning short‑lived
//! compute instances and a Scaleway implementation that powers the MVP
//! lifecycle (create → wait for SSH readiness → destroy).

pub mod backend;
pub mod bench;
pub mod boot_volume;
mod bootstrap;
pub mod cloud_init;
pub mod config;
pub mod config_store;
pub mod init;

mod config_diagnostics;
mod init_composition;
pub mod janitor;
pub mod provenance;
mod provisioned;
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
    ProvisionedDetails,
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
pub use config_store::{ConfigStore, ConfigStoreError, ConfigWriter};
pub use init::{
    InitConfig,
    InitError,
    InitOrchestrator,
    InitOutcome,
    InitRequest,
    InitRequestInputs,
    VolumeIdSource,
};
pub use init_composition::{
    InitCompositionError,
    VOLUME_ID_ENV_VAR,
    environment_volume_id,
    request_from_loaded_config,
};
pub use janitor::{
    EXPIRY_TAG_PREFIX,
    Janitor,
    JanitorConfig,
    JanitorError,
    RUN_TAG_PREFIX,
    SweepSummary,
    TEST_RUN_ID_ENV,
    TEST_RUN_TAG_PREFIX,
};
pub use provenance::{
    CacheRecord,
    CacheSettings,
    CloudInitRecord,
    GitIdentity,
    HostRecord,
    InstanceRecord,
    InvocationRecord,
    ManifestMode,
    ManifestWriter,
    OutcomeRecord,
    ProvenanceError,
    RequestRecord,
    RunManifest,
    RunStatus,
    SourceEnvironment,
    SourceIdentity,
    SourceInput,
    TeardownRecord,
};
pub use provisioning::{NoopReporter, ProvisioningReporter, StderrReporter};
pub use readiness::{AccessReadiness, AccessReadinessFailure};
pub use run::{
    Cancellation,
    MonotonicClock,
    ObservedRun,
    PairedArm,
    PairedArmSchedule,
    PairedOutcome,
    PairedRequest,
    RequestDeadlineError,
    RunError,
    RunGate,
    RunInputs,
    RunOrchestrator,
    RunRecorder,
    RunStop,
    SYSTEM_MONOTONIC_CLOCK,
    ScheduledInvocation,
    SystemMonotonicClock,
    default_command_deadline,
    request_deadline,
};
pub use scaleway::{ScalewayBackend, ScalewayBackendError, UnreadableCreateResponseDetails};
pub use sync::{
    CommandOutput,
    DEFAULT_REMOTE_PATH,
    DEFAULT_SSH_READINESS_INTERVAL,
    DEFAULT_SSH_READINESS_TIMEOUT,
    HOST_PROBE_COMMAND,
    HostProbe,
    HostProbeError,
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
    WrapperOutcome,
    parse_host_probe,
    probe_host,
    probe_host_with_env,
};
pub use volume::{VolumeBackend, VolumeHandle, VolumeRequest};
