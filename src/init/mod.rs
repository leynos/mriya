//! Volume initialization orchestration for `mriya init`.

use std::{fmt::Display, sync::Arc};

use camino::Utf8PathBuf;
use format::{FormatFailure, format_failure_message, format_spawn_failure};
use guards::{refuse_environment_source, refuse_file_source};
use helpers::{format_command, volume_name_for_project, volume_size_bytes};
use mockable::{DefaultEnv, Env};

use crate::{
    backend::{Backend, InstanceHandle, InstanceNetworking, InstanceRequest},
    bootstrap::{self, BootstrapFailure, BootstrapInputs},
    config_store::{ConfigStoreError, ConfigWriter},
    provisioned,
    provisioning::ProvisioningReporter,
    readiness::AccessReadiness,
    sync::{CommandRunner, Syncer},
    volume::{VolumeBackend, VolumeRequest},
};

mod config;
mod debug;
mod guards;

mod error;

mod format;

mod helpers;

mod teardown;

pub use config::InitConfig;
pub use error::{InitConfigError, InitError, InitRequestError};

mod request;
pub use request::{InitRequest, InitRequestInputs, VolumeIdSource};

/// Outcome returned after successfully preparing a cache volume.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct InitOutcome {
    /// Identifier of the newly created volume.
    pub volume_id: String,
    /// Configuration file path that was updated.
    pub config_path: Utf8PathBuf,
}

/// Coordinates volume creation, formatting, and configuration updates.
pub struct InitOrchestrator<B, R: CommandRunner, W> {
    /// Backend that creates the volume and destroys the helper instance.
    ///
    /// The volume is deliberately not destroyed on failure: no method bound
    /// here can delete one, so a failed run leaves it in place (issue #154).
    /// Janitor cleanup is not a safety net for it in general: the janitor
    /// sweeps only volumes carrying an `mriya-test-run-<id>` tag, and this
    /// volume carries one only when `MRIYA_TEST_RUN_ID` holds a non-blank
    /// value. Without that variable the janitor will not remove a leaked
    /// volume, and it remains until an operator deletes it manually.
    backend: B,
    /// Runs the format command on the helper instance over SSH.
    syncer: Syncer<R>,
    /// Records the new volume ID in the configuration file.
    config_writer: W,
    /// Optional sink for the boot plan and the created allocation.
    reporter: Option<Arc<dyn ProvisioningReporter>>,
    /// Policy governing the authenticated SSH readiness gate.
    ///
    /// Formatting runs over SSH, so the helper instance is not usable until
    /// the configured user can authenticate, not merely until its port opens.
    access_readiness: AccessReadiness,
    /// Environment used for identity expansion.
    ///
    /// Production constructors install [`DefaultEnv`]; a caller can inject a
    /// fixed environment with [`Self::with_env`].
    env: Box<dyn Env>,
}

impl<B, R, W> InitOrchestrator<B, R, W>
where
    B: Backend + VolumeBackend,
    B::Error: Display + Send + Sync + std::error::Error + 'static,
    R: CommandRunner,
    W: ConfigWriter,
{
    /// Creates a new init orchestrator.
    #[must_use]
    pub fn new(backend: B, syncer: Syncer<R>, config_writer: W) -> Self {
        Self {
            backend,
            syncer,
            config_writer,
            reporter: None,
            access_readiness: AccessReadiness::default(),
            env: Box::new(DefaultEnv),
        }
    }

    /// Installs a reporter for the boot plan and the created allocation.
    ///
    /// The reported boot disk is the helper instance's, not the cache volume
    /// this command formats. For example, wiring a
    /// [`crate::provisioning::StderrReporter`] makes `mriya init` state the
    /// helper's boot disk before it creates the cache volume.
    #[must_use]
    pub fn with_reporter(mut self, reporter: Arc<dyn ProvisioningReporter>) -> Self {
        self.reporter = Some(reporter);
        self
    }

    /// Overrides the authenticated SSH readiness policy.
    ///
    /// The default probes every five seconds for up to 300 seconds, matching
    /// the Scaleway backend's TCP readiness settings. A shorter policy is
    /// primarily useful in tests that need the gate to give up quickly.
    #[must_use]
    pub const fn with_ssh_readiness_policy(mut self, readiness: AccessReadiness) -> Self {
        self.access_readiness = readiness;
        self
    }

    /// Injects the environment used for `~/` identity expansion.
    ///
    /// Production constructors use [`DefaultEnv`]; tests and embedding callers
    /// can install a fixed environment so no process-wide `HOME` is read.
    #[must_use]
    pub fn with_env(mut self, env: impl Env + 'static) -> Self {
        self.env = Box::new(env);
        self
    }

    /// Executes the cache volume preparation workflow.
    ///
    /// Readiness and formatting run against a borrow of the helper handle, and
    /// the provisioned scope tears the helper down after either outcome. The
    /// configuration is written only after the scope resolves successfully, so
    /// a failed run never records the new volume ID. Mriya sends no explicit
    /// volume-delete request, so a failed run can leave the volume for manual
    /// cleanup; destroying a helper whose detach failed after formatting can
    /// still delete the attached volume. Ownership-aware cleanup is tracked in
    /// issue #154.
    ///
    /// # Parameters
    ///
    /// - `request`: the cache-volume request, including the volume and helper instance settings.
    ///
    /// # Returns
    ///
    /// The created volume identifier and the configuration path that recorded
    /// it.
    ///
    /// # Errors
    ///
    /// Returns [`InitError`] when volume creation, formatting, teardown, or
    /// configuration updates fail.
    pub async fn execute(&self, request: &InitRequest) -> Result<InitOutcome, InitError<B::Error>> {
        self.ensure_configurable(request)?;
        self.check_ssh_access(&request.instance_request.project_id)
            .await?;

        // Reject an impossible boot-storage combination before creating the
        // cache volume, so a preflight refusal costs no volume. A failure
        // after the volume exists leaves it in place: deleting volumes is
        // ownership-aware cleanup, tracked in issue #154.
        let plan = self
            .backend
            .preflight(&request.instance_request)
            .await
            .map_err(InitError::Provision)?;
        if let Some(reporter) = self.reporter.as_deref() {
            reporter.plan_resolved(&plan);
        }

        let volume = self
            .backend
            .create_volume(&request.volume)
            .await
            .map_err(InitError::Volume)?;

        let mut instance_request = request.instance_request.clone();
        instance_request.volume_id = Some(volume.id.clone());
        // Caller-supplied user-data is never forwarded to the formatter helper;
        // only Mriya's own access payload may travel on this request.
        instance_request.cloud_init_user_data = request.helper_user_data.clone();

        let handle = self
            .backend
            .create(&instance_request)
            .await
            .map_err(InitError::Provision)?;

        // The instance is billing from here, so its allocation is reported
        // before readiness checks. The cache line is the volume this run is
        // preparing, taken from the request rather than the boot record.
        if let Some(reporter) = self.reporter.as_deref() {
            reporter.instance_created(&handle, instance_request.volume_id.as_deref());
        }

        let volume_id = volume.id.clone();
        provisioned::with_provisioned(
            handle,
            async |instance: &InstanceHandle| self.run_work(instance, &volume_id).await,
            async |instance, cause| self.tear_down(instance, cause, &volume_id).await,
        )
        .await
        .map_err(|failure| {
            failure.into_error(
                |teardown, error| error.with_teardown_note(teardown),
                |(), error| error.into_init_error(),
            )
        })?;

        let config_path = self
            .config_writer
            .write_volume_id(&volume.id, request.overwrite_existing_volume_id)?;

        Ok(InitOutcome {
            volume_id: volume.id,
            config_path,
        })
    }

    /// Refuses before allocation when the configured SSH access route cannot
    /// be confirmed.
    ///
    /// The check runs after the existing-volume guard and before the cache
    /// volume is created, so a refusal leaves no billable resource. In
    /// `project-key` mode the backend is asked for the project's enabled key
    /// state; `ephemeral` and `external` skip the query. Local prerequisites
    /// such as a readable identity file are checked by the CLI preparation
    /// before the orchestrator is constructed.
    async fn check_ssh_access(&self, project_id: &str) -> Result<(), InitError<B::Error>> {
        crate::ssh_access::check_project_keys(self.syncer.ssh_access(), || {
            self.backend.project_ssh_key_status(project_id)
        })
        .await
        .map_err(|refusal| InitError::SshAccess {
            error: crate::ssh_access::SshAccessError::Refused(refusal),
        })
    }

    /// Fails before creating anything when a volume ID is already configured
    /// and overwriting was not requested.
    ///
    /// A forced run may replace an ID the file holds, because the write changes
    /// what `run` selects. An ID the environment supplies is different: the
    /// file write cannot change it, so the new volume would never be the
    /// effective one. That case fails even with `--force`.
    ///
    /// Only the provenance recorded by the composition root distinguishes the
    /// two. A resolved ID that merely differs from the selected file may be
    /// inherited through `extends`, and forcing a child write does replace an
    /// inherited value. A `File` source that records no ID at all is malformed
    /// and fails in both modes.
    fn ensure_configurable(&self, request: &InitRequest) -> Result<(), InitError<B::Error>> {
        refuse_environment_source(request)?;
        refuse_file_source(request)?;
        self.refuse_stored_id(request)
    }

    /// Refuses a stored ID when overwriting was not requested.
    fn refuse_stored_id(&self, request: &InitRequest) -> Result<(), InitError<B::Error>> {
        let stored = self.config_writer.current_volume_id()?;
        if let Some(existing) = stored
            && !request.overwrite_existing_volume_id
        {
            return Err(InitError::Config(
                ConfigStoreError::VolumeAlreadyConfigured {
                    volume_id: existing,
                },
            ));
        }
        Ok(())
    }

    /// Waits for readiness and formats the cache volume on the helper.
    ///
    /// Readiness is the first step inside the work closure, so a future step
    /// cannot run against a helper whose SSH connection is not authenticated.
    async fn run_work(
        &self,
        handle: &InstanceHandle,
        volume_id: &str,
    ) -> Result<(), InitError<B::Error>> {
        let networking = self.wait_for_readiness(handle).await?;
        self.format_volume(&networking, volume_id)
            .map_err(|failure| InitError::Format {
                message: failure.message,
                source: failure.source,
            })
    }

    /// Waits for the helper's TCP and authenticated SSH readiness.
    async fn wait_for_readiness(
        &self,
        handle: &InstanceHandle,
    ) -> Result<InstanceNetworking, InitError<B::Error>> {
        bootstrap::wait_for_readiness(
            BootstrapInputs {
                backend: &self.backend,
                syncer: &self.syncer,
                handle,
                readiness: self.access_readiness,
            },
            self.env.as_ref(),
        )
        .await
        .map_err(|stop| match stop.failure {
            BootstrapFailure::Backend(source) => InitError::Wait {
                message: stop.message,
                source,
            },
            BootstrapFailure::BackendTimeout => InitError::BootstrapTimeout {
                message: stop.message,
            },
            BootstrapFailure::Authentication(source) => InitError::SshReadiness {
                message: stop.message,
                source,
            },
        })
    }

    /// Formats the volume on the helper instance, failing when the command
    /// cannot be run or exits with anything other than 0.
    fn format_volume(
        &self,
        networking: &InstanceNetworking,
        volume_id: &str,
    ) -> Result<(), FormatFailure> {
        let output = self
            .syncer
            .run_remote_raw_with_env(networking, &format_command(volume_id), self.env.as_ref())
            .map_err(format_spawn_failure)?;

        if output.exit_code == Some(0) {
            return Ok(());
        }

        Err(FormatFailure {
            message: format_failure_message(&output),
            source: None,
        })
    }
}

#[cfg(test)]
mod tests;
