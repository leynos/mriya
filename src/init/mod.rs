//! Volume initialization orchestration for `mriya init`.

use std::{fmt::Display, sync::Arc};

use camino::Utf8PathBuf;
use format::{FormatFailure, format_failure_message, format_spawn_failure};
use guards::{refuse_environment_source, refuse_file_source};
use helpers::{format_command, volume_name_for_project, volume_size_bytes};
use mockable::{DefaultEnv, Env};

use crate::{
    backend::{Backend, InstanceHandle, InstanceNetworking, InstanceRequest},
    config_store::{ConfigStoreError, ConfigWriter},
    provisioning::ProvisioningReporter,
    readiness::AccessReadiness,
    sync::{CommandRunner, Syncer},
    teardown::append_teardown_note,
    volume::{VolumeBackend, VolumeHandle, VolumeRequest},
};

mod config;
mod debug;
mod guards;

mod error;

mod format;

mod helpers;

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

/// The inputs the authentication step needs after the TCP wait.
struct AuthenticationStep<'a> {
    /// How to reach the helper instance.
    networking: &'a InstanceNetworking,
    /// Cache volume the helper holds, to detach on failure.
    volume_id: &'a str,
    /// Time left in the shared bootstrap budget.
    readiness: AccessReadiness,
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
    /// # Errors
    ///
    /// Returns [`InitError`] when volume creation, formatting, teardown, or
    /// configuration updates fail.
    pub async fn execute(&self, request: &InitRequest) -> Result<InitOutcome, InitError<B::Error>> {
        self.ensure_configurable(request)?;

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

        let (handle, networking) = self.prepare_instance(request, &volume).await?;
        let format_result = self.format_volume(&networking, &volume.id);
        self.handle_failure_or_destroy(&handle, format_result, |message, failure| {
            InitError::Format {
                message,
                source: failure.source,
            }
        })
        .await?;

        let detach_result = self.backend.detach_volume(&handle, &volume.id).await;
        self.handle_failure_or_destroy(&handle, detach_result, |message, err| InitError::Detach {
            message,
            source: err,
        })
        .await?;

        self.backend
            .destroy(handle)
            .await
            .map_err(InitError::Teardown)?;

        let config_path = self
            .config_writer
            .write_volume_id(&volume.id, request.overwrite_existing_volume_id)?;

        Ok(InitOutcome {
            volume_id: volume.id,
            config_path,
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

    /// Creates a helper instance with the new volume attached and waits for it
    /// to be reachable.
    ///
    /// Cloud-init user-data is cleared so the helper boots with defaults.
    async fn prepare_instance(
        &self,
        request: &InitRequest,
        volume: &VolumeHandle,
    ) -> Result<(InstanceHandle, InstanceNetworking), InitError<B::Error>> {
        let mut instance_request = request.instance_request.clone();
        instance_request.volume_id = Some(volume.id.clone());
        instance_request.cloud_init_user_data = None;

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

        // One budget covers the TCP pre-gate and authentication, so a helper
        // cannot spend the TCP budget and then a second one on authentication.
        let bootstrap_started = tokio::time::Instant::now();
        let budget = self.access_readiness.budget();
        let networking = self
            .wait_for_tcp_ready_or_destroy(&handle, budget, &volume.id)
            .await?;
        let remaining = self
            .access_readiness
            .remaining_after(bootstrap_started.elapsed());
        self.wait_for_authenticated_ssh_or_destroy(
            &handle,
            AuthenticationStep {
                networking: &networking,
                volume_id: &volume.id,
                readiness: remaining,
            },
        )
        .await?;
        Ok((handle, networking))
    }

    /// Waits for SSH readiness, destroying the instance if that fails.
    async fn wait_for_tcp_ready_or_destroy(
        &self,
        handle: &InstanceHandle,
        budget: std::time::Duration,
        volume_id: &str,
    ) -> Result<InstanceNetworking, InitError<B::Error>> {
        match tokio::time::timeout(budget, self.backend.wait_for_ready(handle)).await {
            Ok(Ok(net)) => Ok(net),
            Ok(Err(err)) => {
                let message = self.destroy_with_note(handle, &err).await;
                Err(InitError::Wait {
                    message,
                    source: err,
                })
            }
            Err(_) => {
                let mut message = format!(
                    "the shared bootstrap budget of {budget:?} expired before the helper \
                     became TCP-ready"
                );
                if let Err(detach) = self.backend.detach_volume(handle, volume_id).await {
                    message.push_str(" (cache detach also failed: ");
                    message.push_str(&detach.to_string());
                    message.push(')');
                }
                let message_with_teardown = self.destroy_with_note(handle, &message).await;
                Err(InitError::BootstrapTimeout {
                    message: message_with_teardown,
                })
            }
        }
    }

    /// Waits until the configured user can authenticate over SSH, detaching the
    /// cache and destroying the helper instance if that fails.
    ///
    /// The cache volume is detached before the helper is destroyed because
    /// Scaleway warns that deleting a server can delete attached volumes. A
    /// detach failure is recorded in the message, but the helper is still
    /// destroyed so a failed init does not leave a billable instance behind.
    async fn wait_for_authenticated_ssh_or_destroy(
        &self,
        handle: &InstanceHandle,
        step: AuthenticationStep<'_>,
    ) -> Result<(), InitError<B::Error>> {
        match self
            .syncer
            .wait_for_authenticated_ssh_with_env(step.networking, step.readiness, self.env.as_ref())
            .await
        {
            Ok(()) => Ok(()),
            Err(err) => {
                let mut message = err.to_string();
                if let Err(detach) = self.backend.detach_volume(handle, step.volume_id).await {
                    message.push_str(" (cache detach also failed: ");
                    message.push_str(&detach.to_string());
                    message.push(')');
                }
                let message_with_teardown = self.destroy_with_note(handle, &message).await;
                Err(InitError::SshReadiness {
                    message: message_with_teardown,
                    source: err,
                })
            }
        }
    }

    /// Passes `Ok` through. On failure, destroys the instance and builds the
    /// error with `make_error` from the message and original error.
    async fn handle_failure_or_destroy<E>(
        &self,
        handle: &InstanceHandle,
        result: Result<(), E>,
        make_error: impl FnOnce(String, E) -> InitError<B::Error>,
    ) -> Result<(), InitError<B::Error>>
    where
        E: Display,
    {
        match result {
            Ok(()) => Ok(()),
            Err(err) => {
                let message = self.destroy_with_note(handle, &err).await;
                Err(make_error(message, err))
            }
        }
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

    /// Destroys the instance and returns `err` as text, with a note appended
    /// when the teardown also fails.
    async fn destroy_with_note<E: Display>(&self, handle: &InstanceHandle, err: &E) -> String {
        let teardown_error = self.backend.destroy(handle.clone()).await.err();
        append_teardown_note(err.to_string(), teardown_error.as_ref())
    }
}

#[cfg(test)]
mod tests;
