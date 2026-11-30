//! Recording run facts into the provenance manifest.
//!
//! The orchestrator writes through this recorder rather than reaching into the
//! manifest itself, so every section is populated from the same inputs and a
//! failure path cannot forget to record the fact it knows. The recorder never
//! changes what a run does: it only stores what already happened.

use super::host::HostProbe;
use crate::{
    backend::{InstanceHandle, InstanceRequest},
    provenance::{
        CacheRecord,
        CloudInitRecord,
        HostRecord,
        InstanceRecord,
        InvocationRecord,
        RequestRecord,
        RunManifest,
        RunStatus,
        TeardownRecord,
        now_rfc3339,
        sha256_bytes,
    },
    scaleway::provider_id,
    sync::SyncConfig,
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
    /// let mut manifest = RunManifest::new("run-1", ManifestMode::Run, request);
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
    pub fn record_request(&mut self, request: &InstanceRequest, sync: &SyncConfig) {
        self.manifest.request = RequestRecord {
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
        };
        self.manifest.cache = Some(CacheRecord {
            volume_id: request.volume_id.clone(),
            mount_path: sync.volume_mount_path.clone(),
            route_build_caches: sync.route_build_caches,
            create_cache_directories: sync.create_cache_directories,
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
    pub fn record_created(&mut self, handle: &InstanceHandle) {
        let root = handle.boot_volume.as_ref();
        let provisioned = handle.provisioned.as_ref();
        self.manifest.instance = Some(InstanceRecord {
            id: handle.id.clone(),
            zone: handle.zone.clone(),
            root_volume_id: root.map(|allocation| allocation.root.id.clone()),
            root_volume_type: root
                .map(|allocation| provider_id(allocation.root.volume_type).to_owned()),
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
        facts.probe_error.clone_from(&probe.error);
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
    pub fn record_teardown(&mut self, succeeded: bool, message: Option<String>) {
        self.manifest.teardown = Some(TeardownRecord {
            finished_at: now_rfc3339(),
            succeeded,
            message,
        });
    }

    /// Records the final outcome and completion timestamp.
    pub fn finish(&mut self, status: RunStatus, exit_code: Option<i32>, message: Option<String>) {
        self.manifest.set_outcome(status, exit_code, message);
    }
}

#[cfg(test)]
mod tests {
    //! Recorder field mapping.

    use super::{HostProbe, InvocationTiming, RunRecorder};
    use crate::{
        backend::{InstanceHandle, InstanceRequest, ProvisionedDetails},
        boot_volume::{
            BootVolumeAllocation,
            BootVolumePlan,
            BootVolumeRequest,
            BootVolumeType,
            CompatibilityDefault,
            RootVolume,
        },
        provenance::{
            HostRecord,
            ManifestMode,
            RequestRecord,
            RunManifest,
            RunStatus,
            sha256_bytes,
        },
        sync::SyncConfig,
    };

    fn sync_config() -> SyncConfig {
        SyncConfig {
            rsync_bin: String::from("rsync"),
            ssh_bin: String::from("ssh"),
            ssh_user: String::from("ubuntu"),
            remote_path: String::from("/remote/project"),
            ssh_batch_mode: true,
            ssh_strict_host_key_checking: false,
            ssh_known_hosts_file: String::from("/dev/null"),
            ssh_identity_file: None,
            volume_mount_path: String::from("/mriya"),
            route_build_caches: true,
            create_cache_directories: true,
        }
    }

    fn request() -> InstanceRequest {
        InstanceRequest::builder()
            .image_label("ubuntu")
            .instance_type("DEV1-S")
            .zone("fr-par-1")
            .project_id("project")
            .architecture("x86_64")
            .volume_id(Some(String::from("vol-cache")))
            .boot_volume(BootVolumeRequest::new(BootVolumeType::Local, 20))
            .run_id(Some(String::from("run-1")))
            .expires_at_unix_seconds(Some(1_800_000_000))
            .cloud_init_user_data(Some(String::from("#cloud-config\npackages: []\n")))
            .build()
            .expect("the request should build")
    }

    fn manifest() -> RunManifest {
        RunManifest::new(
            "run-1",
            ManifestMode::Run,
            RequestRecord::from_request(&request()),
        )
    }

    #[test]
    fn the_request_record_keeps_the_payload_out_but_digests_it() {
        let payload = String::from("#cloud-config\npackages: []\n");
        let request = request();
        let mut manifest = manifest();
        {
            let mut recorder = RunRecorder::new(&mut manifest, vec![String::from("echo")]);
            recorder.record_request(&request, &sync_config());
        }

        assert_eq!(manifest.request.instance_type, "DEV1-S");
        assert_eq!(manifest.request.boot_volume_type.as_deref(), Some("l_ssd"));
        assert_eq!(manifest.request.boot_volume_size_gb, Some(20));
        assert_eq!(manifest.request.run_id.as_deref(), Some("run-1"));
        assert_eq!(
            manifest.request.expires_at_unix_seconds,
            Some(1_800_000_000)
        );
        let cache = manifest.cache.as_ref().expect("the cache record");
        assert_eq!(cache.volume_id.as_deref(), Some("vol-cache"));
        let cloud_init = manifest.cloud_init.as_ref().expect("the cloud-init record");
        assert!(cloud_init.requested);
        let expected = sha256_bytes(payload.as_bytes());
        assert_eq!(cloud_init.sha256.as_deref(), Some(expected.as_str()));
        let serialized = serde_json::to_string(&manifest).expect("the manifest should encode");
        assert!(
            !serialized.contains("packages:"),
            "the payload itself must not be recorded"
        );
    }

    #[test]
    fn the_created_record_separates_submitted_and_reported_identity() {
        let plan = BootVolumePlan::new(
            BootVolumeType::Local,
            20_000_000_000,
            CompatibilityDefault::default(),
        );
        let handle = InstanceHandle {
            id: String::from("srv-1"),
            zone: String::from("fr-par-1"),
            boot_volume: Some(BootVolumeAllocation {
                plan,
                root: RootVolume {
                    id: String::from("vol-root"),
                    volume_type: BootVolumeType::Local,
                    size_bytes: 20_000_000_000,
                },
            }),
            provisioned: Some(ProvisionedDetails {
                submitted_image_id: Some(String::from("img-submitted")),
                provider_image_id: Some(String::from("img-reported")),
                provider_image_name: Some(String::from("Ubuntu")),
                reported_commercial_type: Some(String::from("DEV1-S")),
            }),
        };
        let mut manifest = manifest();
        {
            let mut recorder = RunRecorder::new(&mut manifest, vec![String::from("echo")]);
            recorder.record_created(&handle);
        }

        let instance = manifest.instance.as_ref().expect("the instance record");
        assert_eq!(instance.id, "srv-1");
        assert_eq!(instance.root_volume_id.as_deref(), Some("vol-root"));
        assert_eq!(instance.root_volume_type.as_deref(), Some("l_ssd"));
        assert_eq!(
            instance.submitted_image_id.as_deref(),
            Some("img-submitted")
        );
        assert_eq!(instance.provider_image_id.as_deref(), Some("img-reported"));
        assert_eq!(instance.reported_commercial_type.as_deref(), Some("DEV1-S"));
    }

    #[test]
    fn the_host_record_keeps_the_probe_failure() {
        let mut manifest = manifest();
        {
            let mut recorder = RunRecorder::new(&mut manifest, vec![String::from("echo")]);
            let probe = HostProbe {
                facts: HostRecord {
                    kernel: Some(String::from("6.8.0")),
                    ..HostRecord::default()
                },
                error: Some(String::from("probe failed")),
            };
            recorder.record_host(&probe);
        }

        let host = manifest.host.as_ref().expect("the host record");
        assert_eq!(host.kernel.as_deref(), Some("6.8.0"));
        assert_eq!(host.probe_error.as_deref(), Some("probe failed"));
    }

    #[test]
    fn recording_an_invocation_keeps_the_command_vector() {
        let mut manifest = manifest();
        {
            let mut recorder = RunRecorder::new(
                &mut manifest,
                vec![String::from("cargo"), String::from("test")],
            );
            let invocation = recorder.single_invocation(InvocationTiming {
                started_at: String::from("start"),
                finished_at: String::from("finish"),
                exit_code: Some(7),
                error: None,
            });
            recorder.record_invocation(invocation);
        }

        let recorded = manifest.invocations.first().expect("one invocation");
        assert_eq!(recorded.command, vec!["cargo", "test"]);
        assert_eq!(recorded.exit_code, Some(7));
        assert!(recorded.arm.is_none());
    }

    #[test]
    fn finishing_records_the_status_and_completion_time() {
        let mut manifest = manifest();
        {
            let mut recorder = RunRecorder::new(&mut manifest, Vec::new());
            recorder.finish(
                RunStatus::CommandFailed,
                Some(9),
                Some(String::from("boom")),
            );
        }

        assert_eq!(manifest.outcome.status, RunStatus::CommandFailed);
        assert_eq!(manifest.outcome.exit_code, Some(9));
        assert!(manifest.finished_at.is_some());
    }
}
