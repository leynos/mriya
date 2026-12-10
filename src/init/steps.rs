//! Init orchestration steps that touch the backend or configuration.

use super::{
    error::InitError,
    format::format_error,
    orchestrator::InitOrchestrator,
    recovery::recovery_steps,
    request::InitRequest,
    rollback::RollbackTarget,
};
use crate::{
    backend::{Backend, InstanceHandle},
    config_store::{ConfigStoreError, ConfigWriter},
    sync::CommandRunner,
    volume::{VolumeBackend, VolumeHandle, VolumeStatus},
};

impl<B, R, W> InitOrchestrator<B, R, W>
where
    B: Backend + VolumeBackend,
    B::Error: std::fmt::Display + Send + Sync + std::error::Error + 'static,
    R: CommandRunner,
    W: ConfigWriter,
{
    /// Creates the formatter with the new volume attached, then prepares it.
    ///
    /// The created instance is destroyed by [`Self::teardown_formatter`] on
    /// success; a failure here rolls it back instead, so no server is left
    /// billing.
    ///
    /// # Errors
    ///
    /// Returns the instance creation or preparation failure after rollback.
    pub(super) async fn provision_formatter(
        &self,
        request: &InitRequest,
        volume: &VolumeHandle,
    ) -> Result<InstanceHandle, InitError<B::Error>> {
        let mut instance_request = request.instance_request.clone();
        instance_request.volume_id = Some(volume.id.clone());
        instance_request.cloud_init_user_data = None;

        let handle = match self.backend.create(&instance_request).await {
            Ok(handle) => handle,
            Err(source) => return Err(self.rollback_provision_failure(volume, source).await),
        };
        // The instance is billing from here, so its allocation is reported
        // before readiness checks. The cache line is the volume this run is
        // preparing, taken from the request rather than the boot record.
        if let Some(reporter) = self.reporter.as_deref() {
            reporter.instance_created(&handle, instance_request.volume_id.as_deref());
        }

        if let Err(error) = self.prepare_volume(&handle, volume).await {
            return Err(self
                .rollback(
                    volume,
                    RollbackTarget {
                        handle: Some(&handle),
                        cache_may_be_attached: false,
                    },
                    error,
                )
                .await);
        }
        Ok(handle)
    }

    /// Waits for the formatter, then formats the new volume.
    ///
    /// Both steps share one rollback boundary in [`Self::execute`], so a new
    /// preparation step cannot bypass cleanup by returning early.
    pub(super) async fn prepare_volume(
        &self,
        handle: &InstanceHandle,
        volume: &VolumeHandle,
    ) -> Result<(), InitError<B::Error>> {
        let readiness = crate::bootstrap::wait_for_readiness(
            crate::bootstrap::BootstrapInputs {
                backend: &self.backend,
                syncer: &self.syncer,
                handle,
                readiness: self.access_readiness,
            },
            self.env.as_ref(),
        )
        .await;
        let networking = match readiness {
            Ok(networking) => networking,
            Err(stop) => {
                return Err(match stop.failure {
                    crate::bootstrap::BootstrapFailure::Backend(source) => InitError::Wait {
                        message: stop.message,
                        source: Box::new(source),
                    },
                    crate::bootstrap::BootstrapFailure::BackendTimeout => {
                        InitError::BootstrapTimeout {
                            message: stop.message,
                        }
                    }
                    crate::bootstrap::BootstrapFailure::Authentication(source) => {
                        InitError::SshReadiness {
                            message: stop.message,
                            source,
                        }
                    }
                });
            }
        };
        self.format_volume(&networking, &volume.id)
            .map_err(|failure| format_error(&volume.id, failure))
    }

    /// Tears the formatter down and deletes the detached volume if needed.
    ///
    /// Only a destroy failure proves the cache was detached, so only that
    /// stage deletes the volume this run created. A stop or detach failure
    /// leaves the server and volume in an unknown state, so the error is
    /// reported without touching the volume.
    pub(super) async fn teardown_formatter(
        &self,
        handle: &InstanceHandle,
        volume: &VolumeHandle,
    ) -> Result<(), InitError<B::Error>> {
        match self.backend.teardown(handle, Some(&volume.id)).await {
            Ok(()) => Ok(()),
            Err(failure) if failure.stage == crate::volume::TeardownStage::Destroying => {
                self.delete_detached_volume(handle, volume, failure).await
            }
            Err(failure) => {
                let recovery = recovery_steps(failure.stage, handle, volume);
                Err(InitError::FormatterTeardown {
                    message: format!(
                        "formatter {} ({}) failed: {}; cache volume {} in zone {}: {recovery}",
                        handle.id,
                        failure.stage.as_str(),
                        failure.source,
                        volume.id,
                        volume.zone
                    ),
                    source: Box::new(failure.source),
                })
            }
        }
    }

    /// Deletes the owned volume after the formatter's destroy failed.
    ///
    /// The formatter is detached at this stage, so the volume can be removed.
    /// The destroy failure is reported either way; the manual recovery command
    /// appears only when this deletion also fails.
    pub(super) async fn delete_detached_volume(
        &self,
        handle: &InstanceHandle,
        volume: &VolumeHandle,
        failure: crate::volume::TeardownFailure<B::Error>,
    ) -> Result<(), InitError<B::Error>> {
        let destroy_message = failure.source.to_string();
        Err(match self.backend.delete_volume(volume).await {
            Ok(()) => InitError::FormatterTeardown {
                message: format!(
                    "{destroy_message}; the detached cache volume {} was deleted; remove formatter {} with `scw instance server delete {} zone={}`",
                    volume.id, handle.id, handle.id, volume.zone
                ),
                source: Box::new(failure.source),
            },
            Err(error) => InitError::TeardownAfterDetach {
                volume_id: volume.id.clone(),
                zone: volume.zone.clone(),
                message: format!(
                    "{destroy_message}; deleting the detached volume {} in zone {} failed: {error}; remove formatter {} with `scw instance server delete {} zone={}`",
                    volume.id, volume.zone, handle.id, handle.id, volume.zone
                ),
                source: Box::new(failure.source),
            },
        })
    }

    /// Creates the cache volume and waits for its documented ready state.
    ///
    /// A failure after creation rolls the owned volume back, so a volume that
    /// never becomes available does not outlive the command that made it.
    pub(super) async fn create_ready_volume(
        &self,
        request: &InitRequest,
    ) -> Result<VolumeHandle, InitError<B::Error>> {
        let volume = self
            .backend
            .create_volume(&request.volume)
            .await
            .map_err(|source| InitError::Volume(Box::new(source)))?;

        if let Err(source) = self
            .backend
            .wait_for_volume_status(&volume.zone, &volume.id, VolumeStatus::Available)
            .await
        {
            let message = source.to_string();
            let error = InitError::VolumeReady {
                message,
                source: Box::new(source),
            };
            return Err(self
                .rollback(
                    &volume,
                    RollbackTarget {
                        handle: None,
                        cache_may_be_attached: false,
                    },
                    error,
                )
                .await);
        }

        Ok(volume)
    }

    /// Refuses a replacement when either configured ID names a legacy volume.
    ///
    /// Both the file value and an effective `SCW_DEFAULT_VOLUME_ID` are
    /// checked, because the environment keeps winning after the file is
    /// rewritten.
    pub(super) async fn ensure_replaceable(
        &self,
        request: &InitRequest,
        file_volume_id: Option<&str>,
    ) -> Result<(), InitError<B::Error>> {
        let mut checked = Vec::new();
        for id in [
            file_volume_id,
            request.environment_volume_id(),
            request.effective_volume_id(),
        ]
        .into_iter()
        .flatten()
        {
            if checked.contains(&id) {
                continue;
            }
            checked.push(id);
            self.refuse_legacy_volume(request, id).await?;
        }
        Ok(())
    }

    /// Refuses to replace a configured volume that uses the legacy storage
    /// class, naming the migration instead.
    ///
    /// A forced init would otherwise record a new, empty volume while the old
    /// cache's data stayed behind, and later runs would silently start cold.
    /// A lookup failure is reported as [`InitError::VolumeLookup`] rather than
    /// guessed: a legacy volume may be invisible through the Block Storage API,
    /// so an absent-looking read is not proof that replacing the ID is safe.
    pub(super) async fn refuse_legacy_volume(
        &self,
        request: &InitRequest,
        volume_id: &str,
    ) -> Result<(), InitError<B::Error>> {
        match self
            .backend
            .get_volume(&request.volume.zone, volume_id)
            .await
        {
            Ok(state) if state.is_legacy() => Err(InitError::Config(
                ConfigStoreError::LegacyVolumeConfigured {
                    volume_id: volume_id.to_owned(),
                    guidance: String::from(concat!(
                        "follow the snapshot export/import steps in docs/cache-volume-migration.md; ",
                        "its step 4 records the migrated volume ID, so do not create another ",
                        "volume with mriya init afterwards"
                    )),
                },
            )),
            Ok(_) => Ok(()),
            // Nothing has been created at this point, so the failure is a
            // lookup failure rather than a create failure.
            Err(error) => Err(InitError::VolumeLookup {
                volume_id: volume_id.to_owned(),
                source: Box::new(error),
            }),
        }
    }

    /// Resolves and reports the formatter's boot plan before any allocation.
    ///
    /// Rejecting an impossible boot-storage combination here means a preflight
    /// refusal costs no cache volume. A failure after the volume exists leaves
    /// it in place: deleting volumes is ownership-aware cleanup, tracked in
    /// issue #154.
    pub(super) async fn report_boot_plan(
        &self,
        request: &InitRequest,
    ) -> Result<(), InitError<B::Error>> {
        let plan = self
            .backend
            .preflight(&request.instance_request)
            .await
            .map_err(|error| InitError::Provision(Box::new(error)))?;
        if let Some(reporter) = self.reporter.as_deref() {
            reporter.plan_resolved(&plan);
        }
        Ok(())
    }

    /// Records the new volume identifier, rolling the volume back when the
    /// configuration update fails.
    ///
    /// A configuration that was renamed but not flushed may already name the
    /// new volume, so that failure keeps the volume: deleting it would leave a
    /// stale identifier pointing at nothing.
    pub(super) async fn write_volume_id(
        &self,
        volume: &VolumeHandle,
        request: &InitRequest,
        checked_file_volume_id: Option<&str>,
    ) -> Result<camino::Utf8PathBuf, InitError<B::Error>> {
        // Bind a forced replacement to the file value that passed the legacy
        // check, so a concurrent edit cannot make the writer publish over an
        // unchecked volume. A platform without an advisory file lock cannot
        // serialize that binding, so `execute` refuses `--force` there before
        // any allocation; the store keeps its own refusal as a backstop.
        let expected_previous = request
            .overwrite_existing_volume_id
            .then_some(checked_file_volume_id);
        match self.config_writer.write_volume_id(
            &volume.id,
            request.overwrite_existing_volume_id,
            expected_previous,
        ) {
            Ok(path) => Ok(path),
            Err(error) => {
                let init_error = InitError::Config(error);
                if matches!(
                    init_error,
                    InitError::Config(ConfigStoreError::NotDurable { .. })
                ) {
                    return Err(init_error);
                }
                Err(self
                    .rollback(
                        volume,
                        RollbackTarget {
                            handle: None,
                            cache_may_be_attached: false,
                        },
                        init_error,
                    )
                    .await)
            }
        }
    }

    /// Builds the warning shown when the environment overrides the new ID.
    pub(super) fn environment_override_warning(
        volume: &VolumeHandle,
        request: &InitRequest,
    ) -> Option<String> {
        request
            .environment_volume_id()
            .filter(|effective| *effective != volume.id)
            .map(|effective| {
                format!(
                    "SCW_DEFAULT_VOLUME_ID={effective} still overrides the new default_volume_id={}; unset it to use the new cache volume",
                    volume.id
                )
            })
    }
}
