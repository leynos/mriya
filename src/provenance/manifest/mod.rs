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

mod constructors;

pub use super::request_record::RequestRecord;
use super::{GitIdentity, PinnedInput, cache::CacheRecord};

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
    /// Arm name the source ran as, for a comparison; `None` for a single run.
    ///
    /// The name is what associates a staged tree with the arm labels its
    /// invocations carry, so a reader can attribute each invocation to a
    /// commit and digest even from a partial manifest.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub arm: Option<String>,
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
    /// RFC 3339 UTC timestamp the guest's own clock reported when probed.
    ///
    /// This is the guest's view of time, not the client's, so a skewed guest
    /// clock can be told apart from the client timestamps.
    pub remote_utc_clock: Option<String>,
    /// Why the probe failed, when it produced no usable facts.
    pub probe_error: Option<String>,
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

impl OutcomeRecord {
    /// Creates one run outcome.
    #[must_use]
    pub const fn new(status: RunStatus, exit_code: Option<i32>, message: Option<String>) -> Self {
        Self {
            status,
            exit_code,
            message,
        }
    }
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
    /// Version of the `mriya` binary that produced this record.
    ///
    /// A reader uses it to tell which client wrote the manifest. It is the
    /// crate's own version, not a provider or tool version.
    pub mriya_version: String,
    /// RFC 3339 timestamp when the instance reported ready.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ready_at: Option<String>,
    /// RFC 3339 timestamp when the staged source finished transferring.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub synced_at: Option<String>,
    /// RFC 3339 timestamp when the run finished.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finished_at: Option<String>,
    /// RFC 3339 timestamp when the provider reported the instance created.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub instance_created_at: Option<String>,
    /// The instance request that was submitted.
    ///
    /// `None` only for a partial failure record written before the request
    /// could be built, such as a configuration or lifetime failure.
    #[serde(default)]
    pub request: Option<RequestRecord>,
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
