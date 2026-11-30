//! Preparing the instance and both arms before the comparison schedule.
//!
//! Kept apart from the schedule so allocation, cache mounting, arm-target
//! creation and the two exact transfers read as one preparation sequence.

use camino::Utf8PathBuf;
use shell_escape::unix::escape;

use super::{
    RunError,
    RunOrchestrator,
    RunRecorder,
    VolumePhase,
    compare_support::PairedResources,
};
use crate::{
    backend::{Backend, InstanceRequest},
    bench::record::PhaseKind,
    sync::{CommandRunner, SyncConfig},
};

impl<B, R> RunOrchestrator<B, R>
where
    B: Backend,
    B::Error: std::fmt::Display + Send + Sync + std::error::Error + 'static,
    R: CommandRunner,
{
    /// Mounts the cache, prepares arm directories, transfers both arms and
    /// waits for cloud-init.
    pub(super) async fn prepare_paired(
        &self,
        request: &InstanceRequest,
        resources: &PairedResources<'_>,
        recorder: &mut RunRecorder<'_>,
    ) -> Result<(), RunError<B::Error>> {
        let volume = VolumePhase {
            handle: resources.handle,
            networking: resources.networking,
            request,
        };
        self.mount_volume_if_needed(&volume, Some(&mut *recorder))
            .await?;
        if let Err(err) = self.prepare_arm_targets(resources) {
            let message = self
                .destroy_with_note(resources.handle, &err, Some(&mut *recorder))
                .await;
            return Err(RunError::Sync {
                message,
                source: err,
            });
        }
        self.sync_paired_arms(resources, recorder).await?;
        if request.cloud_init_user_data.is_some() {
            self.wait_for_cloud_init(&volume, Some(&mut *recorder))
                .await?;
        }
        Ok(())
    }

    /// Transfers each arm once into its own remote directory.
    async fn sync_paired_arms(
        &self,
        resources: &PairedResources<'_>,
        recorder: &mut RunRecorder<'_>,
    ) -> Result<(), RunError<B::Error>> {
        let remote_path = Utf8PathBuf::from(&self.syncer.config().remote_path);
        if let Err(err) = self
            .syncer
            .ensure_remote_directory(resources.networking, &remote_path)
        {
            let message = self
                .destroy_with_note(resources.handle, &err, Some(&mut *recorder))
                .await;
            return Err(RunError::Sync {
                message,
                source: err,
            });
        }
        for arm in resources.arms {
            let destination = self
                .syncer
                .arm_destination_for(resources.networking, &arm.name);
            let synced = self.observe_sync(PhaseKind::Sync, || {
                self.syncer.sync_exact(arm.source.root(), &destination)
            });
            if let Err(err) = synced {
                let message = self
                    .destroy_with_note(resources.handle, &err, Some(&mut *recorder))
                    .await;
                return Err(RunError::Sync {
                    message,
                    source: err,
                });
            }
        }
        Ok(())
    }

    /// Creates the per-arm Cargo target directories when cache routing is on.
    ///
    /// The directories live under a root-owned mount, so they are created with
    /// `sudo` and the failure is tolerated the same way the shared cache
    /// subdirectories are.
    fn prepare_arm_targets(
        &self,
        resources: &PairedResources<'_>,
    ) -> Result<(), crate::sync::SyncError> {
        let config: &SyncConfig = self.syncer.config();
        if !config.route_build_caches {
            return Ok(());
        }
        let mount = escape(config.volume_mount_path.as_str().into());
        let user = escape(config.ssh_user.as_str().into());
        let targets = resources
            .arms
            .iter()
            .map(|arm| {
                let path = Utf8PathBuf::from(&config.volume_mount_path)
                    .join("target")
                    .join(&arm.name);
                escape(path.as_str().into()).into_owned()
            })
            .collect::<Vec<_>>()
            .join(" ");
        let command = format!(
            concat!(
                "if mountpoint -q {mount} 2>/dev/null; then ",
                "sudo mkdir -p {targets} 2>/dev/null && ",
                "sudo chown {user} {targets} 2>/dev/null || true; fi"
            ),
            mount = mount,
            targets = targets,
            user = user
        );
        self.syncer
            .run_remote_raw(resources.networking, &command)
            .map(|_| ())
    }
}
