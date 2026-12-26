//! Volume initialization orchestration for `mriya init`.
//!
//! Initialization creates a volume, formats it through a helper instance, and
//! records its identifier. Every exit — success, failure, or cancellation —
//! runs the same ownership-aware cleanup. The volume is promoted to `Retained`
//! before that cleanup runs so formatting survives, and a failure before
//! formatting leaves the volume `Owned`, so cleanup deletes it.

use std::{fmt::Display, sync::Arc};

use finish::InitContext;
use guards::{refuse_environment_source, refuse_file_source};
use helpers::{volume_name_for_project, volume_size_bytes};
use mockable::{DefaultEnv, Env};

use crate::{
    backend::{Backend, InstanceHandle, InstanceRequest},
    cancel::{Cancellation, until_cancelled},
    cleanup::{CleanupFailure, CleanupReport},
    config_store::{ConfigStoreError, ConfigWriter},
    ownership::ResourceLedger,
    provisioning::ProvisioningReporter,
    readiness::AccessReadiness,
    sync::{CommandRunner, Syncer},
    volume::{VolumeBackend, VolumeHandle, VolumeRequest},
};

mod config;
mod debug;
mod guards;

mod error;

mod failure;

mod finish;

mod format;

mod helpers;

pub use config::InitConfig;
pub use error::{InitConfigError, InitError, InitErrorKind, InitRequestError};

mod outcome;

pub use outcome::{InitCancelState, InitCancellation, InitNote, InitRecovery, InitWarning};

mod request;
pub use request::{InitRequest, InitRequestInputs, VolumeIdSource};

mod retain;

mod teardown;

mod work;

/// Domain identifier for the configuration file initialization updated.
///
/// The presentation layer maps this location to a path when it prints the
/// outcome; the domain never carries a filesystem path type.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ConfigLocation(String);

impl ConfigLocation {
    /// Creates a configuration location from its textual path.
    ///
    /// # Parameters
    ///
    /// - `location`: textual path of the configuration file for operator messages.
    ///
    /// # Returns
    ///
    /// A configuration location carrying `location`.
    #[must_use]
    pub fn new(location: impl Into<String>) -> Self { Self(location.into()) }

    /// Returns the location as a string slice.
    ///
    /// # Returns
    ///
    /// The textual path supplied when the location was created.
    #[must_use]
    pub fn as_str(&self) -> &str { &self.0 }
}

/// Outcome returned after successfully preparing a cache volume.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct InitOutcome {
    /// Identifier of the newly created volume.
    pub volume_id: String,
    /// Configuration location that was updated.
    pub config_path: ConfigLocation,
    /// Non-fatal notes, such as a journal that could not be removed.
    pub warnings: Vec<InitWarning>,
}

/// Why the initialization steps stopped.
pub(super) enum StepFailure<BackendError>
where
    BackendError: std::error::Error + 'static,
{
    /// A step failed; cleanup still runs.
    Error(InitError<BackendError>),
    /// A signal interrupted a step or arrived between steps.
    Cancelled,
}

/// How ownership-aware cleanup ended.
#[derive(Debug)]
pub(super) enum CleanupOutcome {
    /// Cleanup verified every postcondition.
    Completed(CleanupReport),
    /// Cleanup ran but could not verify its postconditions.
    Failed(CleanupFailure),
    /// A second signal stopped cleanup before it finished.
    Interrupted,
}

/// The helper and inputs the init work closure needs.
struct InitWork<'a> {
    /// The helper instance being formatted.
    handle: &'a InstanceHandle,
    /// The cache volume this run created.
    volume: &'a VolumeHandle,
    /// The run's ownership ledger.
    ledger: &'a ResourceLedger,
    /// Cancellation view shared with the signal listener.
    cancellation: &'a Cancellation,
}

/// Coordinates volume creation, formatting, and configuration updates.
pub struct InitOrchestrator<B, R: CommandRunner, W> {
    /// Backend that creates the volume and cleans up the allocation.
    ///
    /// The volume survives a successful run because it is promoted to
    /// `Retained` before cleanup; a failure before formatting leaves it
    /// `Owned`, so cleanup deletes it rather than leaking an unformatted
    /// volume.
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
    /// Whether the caller already ran the pre-allocation SSH access gate.
    ///
    /// `mriya init` confirms the gate through
    /// [`crate::ssh_access::prepare_gated_init_request`] before building the
    /// orchestrator and sets this to avoid a second provider query. Direct
    /// callers leave it false and keep the gate after the existing-volume guard
    /// and before volume creation.
    ssh_access_checked: bool,
}

impl<B, R, W> InitOrchestrator<B, R, W>
where
    B: Backend + VolumeBackend,
    B::Error: Display + Send + Sync + std::error::Error + 'static,
    R: CommandRunner,
    W: ConfigWriter,
{
    /// Records that the pre-allocation SSH access gate already ran.
    ///
    /// `mriya init` calls
    /// [`crate::ssh_access::prepare_gated_init_request`], which checks the
    /// identity file and queries the project key status once, then builds the
    /// orchestrator with this flag so the query is not repeated. Direct
    /// callers leave the default and keep the gate before volume creation.
    #[must_use]
    pub const fn with_ssh_access_checked(mut self) -> Self {
        self.ssh_access_checked = true;
        self
    }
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
            ssh_access_checked: false,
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
    /// # Parameters
    ///
    /// - `request`: the cache volume and helper-instance parameters to apply.
    /// - `ledger`: the ownership journal every allocation is recorded in.
    /// - `cancellation`: the signal view raced against each awaited step.
    ///
    /// # Returns
    ///
    /// The created volume's identifier, the configuration path that records it,
    /// and any non-fatal notes.
    ///
    /// # Errors
    ///
    /// Returns [`InitError`] when volume creation, formatting, cleanup, or
    /// configuration updates fail, or when a signal interrupts the workflow.
    pub async fn execute(
        &self,
        request: &InitRequest,
        ledger: &ResourceLedger,
        cancellation: &Cancellation,
    ) -> Result<InitOutcome, InitError<B::Error>> {
        self.ensure_configurable(request)?;
        if !self.ssh_access_checked {
            guards::refuse_unconfirmed_access(
                &self.backend,
                &self.syncer,
                &request.instance_request.project_id,
            )
            .await?;
        }
        let context = InitContext {
            request,
            ledger,
            cancellation,
        };

        // Reject an impossible boot-storage combination before creating the
        // cache volume, so a preflight refusal costs no volume. A signal during
        // the preflight allocates nothing, so it is reported without marking
        // the allocation unknown; an ordinary preflight failure still wins
        // when no signal has arrived.
        let preflight = self.backend.preflight(&request.instance_request);
        let plan = match until_cancelled(preflight, cancellation).await {
            None => return Err(self.finish_cancelled(&context).await),
            Some(Err(error)) => return Err(InitError::Provision(error)),
            Some(Ok(plan)) => plan,
        };
        if let Some(reporter) = self.reporter.as_deref() {
            reporter.plan_resolved(&plan);
        }

        let volume = self.create_volume_step(&context).await?;
        self.prepare_and_format(&context, &volume).await
    }

    /// Creates the cache volume, finishing the workflow when that fails.
    ///
    /// A cancellation marks the outcome unknown before cleanup: the POST may
    /// have reached the provider, and a volume it created has no recorded
    /// identifier. A failure before any identifier is recorded needs no volume
    /// context in its error.
    async fn create_volume_step(
        &self,
        context: &InitContext<'_>,
    ) -> Result<VolumeHandle, InitError<B::Error>> {
        let InitContext {
            request,
            ledger,
            cancellation,
        } = *context;
        let created = self.backend.create_volume(&request.volume, ledger);
        match until_cancelled(created, cancellation).await {
            None => {
                ledger.mark_outcome_unknown_tolerant();
                Err(self.finish_cancelled(context).await)
            }
            Some(Err(error)) => Err(self.finish_failure_without_volume(context, error).await),
            Some(Ok(volume)) => Ok(volume),
        }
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
}

#[cfg(test)]
mod tests;
