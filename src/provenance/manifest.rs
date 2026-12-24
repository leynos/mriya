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
    /// Creates a manifest with a supplied creation timestamp.
    ///
    /// The timestamp is supplied rather than read from the wall clock, so the
    /// document type never depends on ambient time. Production callers pass a
    /// clock reading; tests pass a fixed value they can assert exactly.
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
    /// let manifest = RunManifest::new_at(
    ///     "run-1",
    ///     ManifestMode::Run,
    ///     request,
    ///     String::from("2026-01-01T00:00:00Z"),
    /// );
    /// assert_eq!(manifest.outcome.status, RunStatus::Incomplete);
    /// assert_eq!(manifest.created_at, "2026-01-01T00:00:00Z");
    /// ```
    #[must_use]
    pub fn new_at(
        run_id: impl Into<String>,
        mode: ManifestMode,
        request: RequestRecord,
        created_at: String,
    ) -> Self {
        Self {
            schema: RUN_MANIFEST_SCHEMA,
            run_id: run_id.into(),
            mode,
            created_at,
            mriya_version: String::from(env!("CARGO_PKG_VERSION")),
            instance_created_at: None,
            ready_at: None,
            synced_at: None,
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

    /// Records the instant the provider reported the instance created.
    pub fn set_instance_created_at(&mut self, at: String) { self.instance_created_at = Some(at); }

    /// Records the instant the instance reported ready.
    pub fn set_ready_at(&mut self, at: String) { self.ready_at = Some(at); }

    /// Records the instant the staged source finished transferring.
    pub fn set_synced_at(&mut self, at: String) { self.synced_at = Some(at); }

    /// Records the final outcome at a supplied completion timestamp.
    ///
    /// Like [`RunManifest::new_at`], the timestamp is supplied so the document
    /// never reads ambient time.
    ///
    /// # Examples
    ///
    /// ```
    /// use mriya::provenance::{OutcomeRecord, RunStatus};
    /// # use mriya::provenance::{ManifestMode, RequestRecord, RunManifest};
    /// # let request = RequestRecord {
    /// #     image_label: String::from("ubuntu"),
    /// #     instance_type: String::from("DEV1-S"),
    /// #     zone: String::from("fr-par-1"),
    /// #     architecture: String::from("x86_64"),
    /// #     cache_volume_id: None,
    /// #     boot_volume_type: None,
    /// #     boot_volume_size_gb: None,
    /// #     cloud_init_requested: false,
    /// #     run_id: None,
    /// #     expires_at_unix_seconds: None,
    /// # };
    /// let mut manifest = RunManifest::new_at(
    ///     "run-1",
    ///     ManifestMode::Run,
    ///     request,
    ///     String::from("2026-01-01T00:00:00Z"),
    /// );
    /// manifest.set_outcome_at(
    ///     OutcomeRecord::new(RunStatus::Completed, Some(0), None),
    ///     String::from("2026-01-01T00:00:05Z"),
    /// );
    /// assert_eq!(
    ///     manifest.finished_at.as_deref(),
    ///     Some("2026-01-01T00:00:05Z")
    /// );
    /// ```
    pub fn set_outcome_at(&mut self, outcome: OutcomeRecord, finished_at: String) {
        self.outcome = outcome;
        self.finished_at = Some(finished_at);
    }
}
