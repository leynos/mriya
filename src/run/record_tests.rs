//! Recorder field mapping tests.
//!
//! These unit tests exercise `src/run/record.rs` by recording each run fact
//! into a test manifest. They verify that ready, host, sync, invocation and
//! teardown records map to the expected manifest fields and timestamps, so a
//! recorded run cannot silently omit or misattribute a step.

#[cfg(test)]
mod tests {
    //! Recorder field mapping.
    //!
    //! The cases below record each run fact through [`RunRecorder`] and read
    //! the resulting manifest fields back, pinning timestamps, host facts and
    //! teardown notes.

    use super::super::{
        HostProbe,
        HostProbeError,
        record::{InvocationTiming, RunRecorder},
    };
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
    };

    fn cache_settings() -> crate::provenance::CacheSettings {
        crate::provenance::CacheSettings {
            volume_id: Some(String::from("vol-cache")),
            mount_path: String::from("/mriya"),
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

    /// A clock that always reports the same instant.
    #[derive(Debug)]
    struct FixedClock(&'static str);

    impl crate::provenance::Clock for FixedClock {
        fn now_rfc3339(&self) -> String { self.0.to_owned() }

        fn now_unix_seconds(&self) -> Result<u64, crate::provenance::ClockError> {
            Ok(1_767_225_600)
        }
    }

    static FIXED_CLOCK: FixedClock = FixedClock("2026-01-01T00:00:00Z");

    /// Stands in for the backend's provider-vocabulary mapping.
    fn provider_name(volume_type: BootVolumeType) -> String {
        match volume_type {
            BootVolumeType::Local => String::from("l_ssd"),
            BootVolumeType::Sbs => String::from("sbs_volume"),
        }
    }

    #[rstest::fixture]
    fn manifest() -> RunManifest {
        RunManifest::new_at(
            "run-1",
            ManifestMode::Run,
            RequestRecord::from_request(&request(), provider_name),
            String::from("2026-01-01T00:00:00Z"),
        )
    }

    #[rstest::rstest]
    fn the_request_record_keeps_the_payload_out_but_digests_it(
        #[from(manifest)] mut manifest: RunManifest,
    ) {
        let payload = String::from("#cloud-config\npackages: []\n");
        let request = request();
        {
            let mut recorder = RunRecorder::new(&mut manifest, vec![String::from("echo")]);
            recorder.record_request(&request, &cache_settings(), provider_name);
        }

        let recorded = manifest.request.as_ref().expect("the recorded request");
        assert_eq!(recorded.instance_type, "DEV1-S");
        assert_eq!(recorded.boot_volume_type.as_deref(), Some("l_ssd"));
        assert_eq!(recorded.boot_volume_size_gb, Some(20));
        assert_eq!(recorded.run_id.as_deref(), Some("run-1"));
        assert_eq!(recorded.expires_at_unix_seconds, Some(1_800_000_000));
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

    #[rstest::rstest]
    fn the_created_record_separates_submitted_and_reported_identity(
        #[from(manifest)] mut manifest: RunManifest,
    ) {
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
        {
            let mut recorder = RunRecorder::new(&mut manifest, vec![String::from("echo")]);
            recorder.record_created(&handle, provider_name, &crate::provenance::SYSTEM_CLOCK);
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

    #[rstest::rstest]
    fn the_host_record_keeps_the_probe_failure(#[from(manifest)] mut manifest: RunManifest) {
        {
            let mut recorder = RunRecorder::new(&mut manifest, vec![String::from("echo")]);
            let probe = HostProbe {
                facts: HostRecord {
                    kernel: Some(String::from("6.8.0")),
                    ..HostRecord::default()
                },
                error: Some(HostProbeError::CouldNotRun(String::from("probe failed"))),
            };
            recorder.record_host(&probe);
        }

        let host = manifest.host.as_ref().expect("the host record");
        assert_eq!(host.kernel.as_deref(), Some("6.8.0"));
        assert_eq!(
            host.probe_error.as_deref(),
            Some("the host probe could not run: probe failed")
        );
    }

    #[rstest::rstest]
    fn recording_an_invocation_keeps_the_command_vector(
        #[from(manifest)] mut manifest: RunManifest,
    ) {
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

    #[rstest::rstest]
    fn finishing_records_the_status_and_completion_time(
        #[from(manifest)] mut manifest: RunManifest,
    ) {
        {
            let mut recorder = RunRecorder::new(&mut manifest, Vec::new());
            recorder.record_teardown(true, None, &FIXED_CLOCK);
            recorder.finish(
                crate::provenance::OutcomeRecord::new(
                    RunStatus::CommandFailed,
                    Some(9),
                    Some(String::from("boom")),
                ),
                &FIXED_CLOCK,
            );
        }

        assert_eq!(manifest.outcome.status, RunStatus::CommandFailed);
        assert_eq!(manifest.outcome.exit_code, Some(9));
        assert_eq!(
            manifest.finished_at.as_deref(),
            Some("2026-01-01T00:00:00Z")
        );
        let teardown = manifest.teardown.as_ref().expect("the teardown record");
        assert_eq!(teardown.finished_at, "2026-01-01T00:00:00Z");
    }
}
