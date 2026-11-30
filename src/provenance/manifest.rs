//! The versioned run manifest schema.
//!
//! The manifest is the machine-readable answer to "what was measured?". It is
//! deliberately a plain JSON document with nullable sections: a run that never
//! reached provisioning still has a source record and an outcome, while the
//! instance, host and teardown sections stay absent rather than being invented.
//!
//! Configuration values, secrets embedded in configuration, and command output
//! never enter the document. The command vector is recorded verbatim because
//! two attempts are only comparable when their commands are, so a secret must
//! not be passed as a command argument. The cloud-init payload is represented
//! by a digest.

use serde::{Deserialize, Serialize};

use super::{GitIdentity, PinnedInput, writer::now_rfc3339};
use crate::backend::InstanceRequest;

/// Schema version of the manifest this crate writes.
pub const RUN_MANIFEST_SCHEMA: u32 = 1;

/// The kind of run a manifest describes.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ManifestMode {
    /// A single-source remote run.
    Run,
    /// A paired comparison of two sources on one instance.
    Compare,
}

/// How a run ended.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum RunStatus {
    /// The run was created and not yet finished when the manifest was written.
    Incomplete,
    /// The remote command completed with the recorded exit code.
    Completed,
    /// The remote command ran and reported a non-zero exit code.
    CommandFailed,
    /// The run failed before or during a lifecycle step.
    Failed,
    /// A cancellation signal stopped the run before it finished.
    Interrupted,
    /// The run's declared lifetime expired before it finished.
    Expired,
}

/// The source specification a staged arm came from.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "kebab-case", deny_unknown_fields)]
pub enum SourceInput {
    /// A working tree that was copied through the syncer.
    WorkingTree {
        /// Path the caller named.
        path: String,
    },
    /// A Git ref that was resolved and materialized with `git archive`.
    Ref {
        /// Repository the ref belongs to.
        repository: String,
        /// Reference as the caller supplied it.
        reference: String,
        /// Full commit identifier the reference resolved to.
        commit: String,
    },
}

/// Provenance for one staged source.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SourceIdentity {
    /// How the source was named and staged.
    pub input: SourceInput,
    /// Commit the source resolved to, when it is a Git source.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub commit: Option<String>,
    /// Canonical SHA-256 digest of the staged tree.
    pub tree_digest: String,
    /// Number of regular files in the staged tree.
    pub file_count: u64,
    /// Total bytes held by regular files in the staged tree.
    pub total_bytes: u64,
    /// Present lockfile and toolchain pins.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub pinned_inputs: Vec<PinnedInput>,
    /// Git facts, or `null` when they could not be read.
    #[serde(default)]
    pub git: Option<GitIdentity>,
    /// Why Git facts are absent; present only when `git` is `null`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub git_unavailable_reason: Option<String>,
}

/// The instance request as it was submitted.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RequestRecord {
    /// Image label the caller requested.
    pub image_label: String,
    /// Commercial instance type the caller requested.
    pub instance_type: String,
    /// Availability zone the caller requested.
    pub zone: String,
    /// CPU architecture the caller requested.
    pub architecture: String,
    /// Retained cache volume the caller attached, when any.
    pub cache_volume_id: Option<String>,
    /// Boot-volume type the caller requested, as the provider names it.
    pub boot_volume_type: Option<String>,
    /// Boot-volume capacity the caller requested, in decimal gigabytes.
    pub boot_volume_size_gb: Option<u32>,
    /// Whether the request carried cloud-init user-data.
    pub cloud_init_requested: bool,
    /// Run identifier used for provider tagging.
    pub run_id: Option<String>,
    /// Unix timestamp after which the instance should be swept.
    pub expires_at_unix_seconds: Option<u64>,
}

impl RequestRecord {
    /// Builds the submitted-request section from an instance request.
    ///
    /// Cache configuration and the cloud-init digest are added later by the
    /// recorder, which has the sync configuration that describes them.
    ///
    /// # Examples
    ///
    /// ```
    /// use mriya::{InstanceRequest, provenance::RequestRecord};
    ///
    /// let request = InstanceRequest::builder()
    ///     .image_label("ubuntu")
    ///     .instance_type("DEV1-S")
    ///     .zone("fr-par-1")
    ///     .project_id("project")
    ///     .architecture("x86_64")
    ///     .build()?;
    /// let record = RequestRecord::from_request(&request);
    /// assert_eq!(record.instance_type, "DEV1-S");
    /// # Ok::<(), mriya::backend::BackendError>(())
    /// ```
    #[must_use]
    pub fn from_request(request: &InstanceRequest) -> Self {
        Self {
            image_label: request.image_label.clone(),
            instance_type: request.instance_type.clone(),
            zone: request.zone.clone(),
            architecture: request.architecture.clone(),
            cache_volume_id: request.volume_id.clone(),
            boot_volume_type: request
                .boot_volume
                .volume_type
                .map(|volume_type| crate::scaleway::provider_id(volume_type).to_owned()),
            boot_volume_size_gb: request.boot_volume.size_gb,
            cloud_init_requested: request.cloud_init_user_data.is_some(),
            run_id: request.run_id.clone(),
            expires_at_unix_seconds: request.expires_at_unix_seconds,
        }
    }
}

/// What the provider created and reported.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InstanceRecord {
    /// Provider identifier of the instance.
    pub id: String,
    /// Zone the instance lives in.
    pub zone: String,
    /// Root volume identifier the provider reported.
    pub root_volume_id: Option<String>,
    /// Root volume type the provider reported.
    pub root_volume_type: Option<String>,
    /// Root volume size in bytes the provider reported.
    pub root_volume_size_bytes: Option<u64>,
    /// Image identifier this client submitted to the provider.
    pub submitted_image_id: Option<String>,
    /// Image identifier the provider echoed back.
    pub provider_image_id: Option<String>,
    /// Image name the provider echoed back.
    pub provider_image_name: Option<String>,
    /// Commercial type the provider echoed back.
    pub reported_commercial_type: Option<String>,
}

/// What the guest reported about itself.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HostRecord {
    /// CPU model name from the guest.
    pub cpu_model: Option<String>,
    /// Logical CPU count from the guest.
    pub cpu_count: Option<u32>,
    /// Kernel release from the guest.
    pub kernel: Option<String>,
    /// Machine architecture from the guest.
    pub architecture: Option<String>,
    /// RAM the guest reported, in bytes.
    pub memory_bytes: Option<u64>,
    /// Why the probe failed, when it produced no usable facts.
    pub probe_error: Option<String>,
}

/// Cache configuration the run requested.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CacheRecord {
    /// Retained cache volume the run requested.
    pub volume_id: Option<String>,
    /// Mount path used when the volume is attached.
    pub mount_path: String,
    /// Whether build caches were routed into the volume.
    pub route_build_caches: bool,
    /// Whether cache subdirectories were created after mounting.
    pub create_cache_directories: bool,
}

/// Cloud-init provenance without the payload itself.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CloudInitRecord {
    /// Whether user-data was supplied.
    pub requested: bool,
    /// SHA-256 of the supplied payload, when any.
    pub sha256: Option<String>,
    /// Payload length in bytes, when any.
    pub size_bytes: Option<u64>,
}

/// One remote invocation within a run or comparison.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InvocationRecord {
    /// Arm name for a comparison, or `None` for a single-source run.
    pub arm: Option<String>,
    /// Alternating round number for a comparison, counting from one.
    pub round: Option<u32>,
    /// Position within the round, counting from one.
    pub position: Option<u32>,
    /// Exact command vector the invocation ran.
    pub command: Vec<String>,
    /// RFC 3339 timestamp when the invocation started.
    pub started_at: String,
    /// RFC 3339 timestamp when the invocation finished.
    pub finished_at: String,
    /// Exit code the remote command reported.
    pub exit_code: Option<i32>,
    /// Why the invocation could not run or did not finish.
    pub error: Option<String>,
}

/// The run's final outcome.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OutcomeRecord {
    /// How the run ended.
    pub status: RunStatus,
    /// Exit code carried out of the run, when one exists.
    pub exit_code: Option<i32>,
    /// Human-readable failure description, when the run did not complete.
    pub message: Option<String>,
}

/// What happened during teardown.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TeardownRecord {
    /// RFC 3339 timestamp when teardown finished.
    pub finished_at: String,
    /// Whether the provider confirmed the instance was gone.
    pub succeeded: bool,
    /// Why teardown failed, when it did.
    pub message: Option<String>,
}

/// The complete provenance record for one run.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RunManifest {
    /// Schema version this document was written with.
    pub schema: u32,
    /// Identifier shared with the provider tags.
    pub run_id: String,
    /// Whether this describes a run or a comparison.
    pub mode: ManifestMode,
    /// RFC 3339 timestamp when the record was created.
    pub created_at: String,
    /// RFC 3339 timestamp when the run finished.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finished_at: Option<String>,
    /// The instance request that was submitted.
    pub request: RequestRecord,
    /// One entry per staged arm, in declaration order.
    pub sources: Vec<SourceIdentity>,
    /// The created instance, when one was created.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub instance: Option<InstanceRecord>,
    /// What the guest reported about itself.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host: Option<HostRecord>,
    /// Cache configuration the run requested.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache: Option<CacheRecord>,
    /// Cloud-init provenance.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cloud_init: Option<CloudInitRecord>,
    /// Remote invocations in the order they ran.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub invocations: Vec<InvocationRecord>,
    /// Final outcome of the run.
    pub outcome: OutcomeRecord,
    /// Teardown outcome, when teardown was attempted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub teardown: Option<TeardownRecord>,
}

impl RunManifest {
    /// Creates a manifest that has not yet recorded an outcome.
    ///
    /// # Examples
    ///
    /// ```
    /// use mriya::provenance::{ManifestMode, RequestRecord, RunManifest, RunStatus};
    ///
    /// let request = RequestRecord {
    ///     image_label: String::from("ubuntu"),
    ///     instance_type: String::from("DEV1-S"),
    ///     zone: String::from("fr-par-1"),
    ///     architecture: String::from("x86_64"),
    ///     cache_volume_id: None,
    ///     boot_volume_type: None,
    ///     boot_volume_size_gb: None,
    ///     cloud_init_requested: false,
    ///     run_id: None,
    ///     expires_at_unix_seconds: None,
    /// };
    /// let manifest = RunManifest::new("run-1", ManifestMode::Run, request);
    /// assert_eq!(manifest.outcome.status, RunStatus::Incomplete);
    /// ```
    #[must_use]
    pub fn new(run_id: impl Into<String>, mode: ManifestMode, request: RequestRecord) -> Self {
        Self {
            schema: RUN_MANIFEST_SCHEMA,
            run_id: run_id.into(),
            mode,
            created_at: now_rfc3339(),
            finished_at: None,
            request,
            sources: Vec::new(),
            instance: None,
            host: None,
            cache: None,
            cloud_init: None,
            invocations: Vec::new(),
            outcome: OutcomeRecord {
                status: RunStatus::Incomplete,
                exit_code: None,
                message: None,
            },
            teardown: None,
        }
    }

    /// Records the final outcome and completion timestamp.
    pub fn set_outcome(
        &mut self,
        status: RunStatus,
        exit_code: Option<i32>,
        message: Option<String>,
    ) {
        self.outcome = OutcomeRecord {
            status,
            exit_code,
            message,
        };
        self.finished_at = Some(now_rfc3339());
    }
}
