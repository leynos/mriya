//! Recording run facts into the provenance manifest.
//!
//! The orchestrator writes through this recorder rather than reaching into the
//! manifest itself, so every section is populated from the same inputs and a
//! failure path cannot forget to record the fact it knows. The recorder never
//! changes what a run does: it only stores what already happened.

use super::host::HostProbe;
use crate::{
    backend::{InstanceHandle, InstanceRequest},
    boot_volume::BootVolumeType,
    provenance::{
        CacheRecord,
        CacheSettings,
        Clock,
        CloudInitRecord,
        HostRecord,
        InstanceRecord,
        InvocationRecord,
        RequestRecord,
        RunManifest,
        TeardownRecord,
        sha256_bytes,
    },
};

/// The timing and result of one invocation.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct InvocationTiming {
    /// RFC 3339 timestamp when the invocation started.
    pub started_at: String,
    /// RFC 3339 timestamp when the invocation finished.
    pub finished_at: String,
    /// Exit code the remote command reported.
    pub exit_code: Option<i32>,
    /// Why the invocation could not run or did not finish.
    pub error: Option<String>,
}

/// Records run facts into one manifest.
#[derive(Debug)]
pub struct RunRecorder<'a> {
    /// The document being built.
    manifest: &'a mut RunManifest,
    /// The exact command vector the workload runs.
    command: Vec<String>,
}

impl<'a> RunRecorder<'a> {
    /// Creates a recorder for `manifest` and the command vector it describes.
    ///
    /// # Examples
    ///
    /// ```
    /// use mriya::{
    ///     provenance::{ManifestMode, RequestRecord, RunManifest},
    ///     run::RunRecorder,
    /// };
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
    /// let mut manifest = RunManifest::new_at(
    ///     "run-1",
    ///     ManifestMode::Run,
    ///     request,
    ///     String::from("2026-01-01T00:00:00Z"),
    /// );
    /// let recorder = RunRecorder::new(&mut manifest, vec![String::from("echo")]);
    /// assert_eq!(recorder.manifest().run_id, "run-1");
    /// ```
    #[must_use]
    pub const fn new(manifest: &'a mut RunManifest, command: Vec<String>) -> Self {
        Self { manifest, command }
    }

    /// Returns the manifest being built.
    #[must_use]
    pub const fn manifest(&self) -> &RunManifest { self.manifest }

    /// Returns a mutable view of the manifest, for sections the orchestrator
    /// does not own, such as the sources staged by the caller.
    pub const fn manifest_mut(&mut self) -> &mut RunManifest { self.manifest }

    /// Returns the command vector this run executes.
    #[must_use]
    pub fn command(&self) -> &[String] { &self.command }

    /// Records the request, cache configuration and cloud-init digest.
    ///
    /// The cloud-init payload itself is never stored, because it can carry
    /// credentials; its length and digest are enough to tell two payloads
    /// apart.
    pub fn record_request(
        &mut self,
        request: &InstanceRequest,
        cache: &CacheSettings,
        volume_type_name: impl Fn(BootVolumeType) -> String,
    ) {
        // The same constructor the CLI uses before staging, so a manifest
        // written after a staging failure and one written by the orchestrator
        // cannot disagree about the submitted request.
        self.manifest
            .set_request(RequestRecord::from_request(request, volume_type_name));
        self.manifest.cache = Some(CacheRecord {
            volume_id: cache.volume_id.clone(),
            mount_path: cache.mount_path.clone(),
            route_build_caches: cache.route_build_caches,
            create_cache_directories: cache.create_cache_directories,
        });
        self.manifest.cloud_init = Some(request.cloud_init_user_data.as_deref().map_or(
            CloudInitRecord {
                requested: false,
                sha256: None,
                size_bytes: None,
            },
            |payload| CloudInitRecord {
                requested: true,
                sha256: Some(sha256_bytes(payload.as_bytes())),
                size_bytes: Some(u64::try_from(payload.len()).unwrap_or(u64::MAX)),
            },
        ));
    }

    /// Records the identity of the instance the provider created.
    pub fn record_created(
        &mut self,
        handle: &InstanceHandle,
        volume_type_name: impl Fn(BootVolumeType) -> String,
        clock: &dyn Clock,
    ) {
        self.manifest.set_instance_created_at(clock.now_rfc3339());
        let root = handle.boot_volume.as_ref();
        let provisioned = handle.provisioned.as_ref();
        self.manifest.instance = Some(InstanceRecord {
            id: handle.id.clone(),
            zone: handle.zone.clone(),
            root_volume_id: root.map(|allocation| allocation.root.id.clone()),
            root_volume_type: root.map(|allocation| volume_type_name(allocation.root.volume_type)),
            root_volume_size_bytes: root.map(|allocation| allocation.root.size_bytes),
            submitted_image_id: provisioned.and_then(|details| details.submitted_image_id.clone()),
            provider_image_id: provisioned.and_then(|details| details.provider_image_id.clone()),
            provider_image_name: provisioned
                .and_then(|details| details.provider_image_name.clone()),
            reported_commercial_type: provisioned
                .and_then(|details| details.reported_commercial_type.clone()),
        });
    }

    /// Records the host probe, including why it produced no facts.
    pub fn record_host(&mut self, probe: &HostProbe) {
        let mut facts: HostRecord = probe.facts.clone();
        facts.probe_error = probe.error.as_ref().map(ToString::to_string);
        self.manifest.host = Some(facts);
    }

    /// Appends one invocation record.
    pub fn record_invocation(&mut self, invocation: InvocationRecord) {
        self.manifest.invocations.push(invocation);
    }

    /// Builds an invocation record for the single-source workload.
    #[must_use]
    pub fn single_invocation(&self, timing: InvocationTiming) -> InvocationRecord {
        InvocationRecord {
            arm: None,
            round: None,
            position: None,
            command: self.command.clone(),
            started_at: timing.started_at,
            finished_at: timing.finished_at,
            exit_code: timing.exit_code,
            error: timing.error,
        }
    }

    /// Records how teardown ended.
    pub fn record_teardown(&mut self, succeeded: bool, message: Option<String>, clock: &dyn Clock) {
        self.manifest.teardown = Some(TeardownRecord {
            finished_at: clock.now_rfc3339(),
            succeeded,
            message,
        });
    }

    /// Records the instant the instance reported ready.
    pub fn record_ready(&mut self, clock: &dyn Clock) {
        self.manifest.set_ready_at(clock.now_rfc3339());
    }

    /// Records the instant the staged source finished transferring.
    pub fn record_synced(&mut self, clock: &dyn Clock) {
        self.manifest.set_synced_at(clock.now_rfc3339());
    }

    /// Records the final outcome and completion timestamp.
    pub fn finish(&mut self, outcome: crate::provenance::OutcomeRecord, clock: &dyn Clock) {
        self.manifest.set_outcome_at(outcome, clock.now_rfc3339());
    }
}
