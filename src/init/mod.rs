//! Volume initialization orchestration for `mriya init`.
//!
//! Initialization creates a volume, formats it through a helper instance, and
//! records its identifier. Every exit — success, failure, or cancellation —
//! runs the same ownership-aware cleanup. The volume is promoted to `Retained`
//! before that cleanup runs so formatting survives, and a failure before
//! formatting leaves the volume `Owned`, so cleanup deletes it.

use std::{
    fmt::Display,
    sync::{Arc, Mutex, PoisonError},
};

use camino::Utf8PathBuf;
use finish::InitContext;
use format::{format_failure_message, format_spawn_failure};
use guards::{refuse_environment_source, refuse_file_source};
use helpers::{format_command, volume_name_for_project, volume_size_bytes};
use mockable::{DefaultEnv, Env};
use teardown::TeardownOutcome;

use crate::{
    backend::{Backend, InstanceHandle, InstanceNetworking, InstanceRequest},
    bootstrap::BootstrapFailure,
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

pub use outcome::{InitRecovery, render_init_recovery};

mod request;
pub use request::{InitRequest, InitRequestInputs, VolumeIdSource};

mod retain;

mod teardown;

mod work;

/// Outcome returned after successfully preparing a cache volume.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct InitOutcome {
    /// Identifier of the newly created volume.
    pub volume_id: String,
    /// Configuration file path that was updated.
    pub config_path: Utf8PathBuf,
    /// Non-fatal notes, such as a journal that could not be removed.
    pub warnings: Vec<String>,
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

    /// Waits for the helper to accept authenticated SSH.
    async fn wait_for_ready(
        &self,
        handle: &InstanceHandle,
        cancellation: &Cancellation,
    ) -> Result<InstanceNetworking, StepFailure<B::Error>> {
        let readiness = crate::bootstrap::wait_for_readiness(
            crate::bootstrap::BootstrapInputs {
                backend: &self.backend,
                syncer: &self.syncer,
                handle,
                readiness: self.access_readiness,
            },
            self.env.as_ref(),
        );
        match until_cancelled(readiness, cancellation).await {
            None => Err(StepFailure::Cancelled),
            Some(Ok(networking)) => Ok(networking),
            Some(Err(stop)) => Err(StepFailure::Error(match stop.failure {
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
            })),
        }
    }

    /// Formats the volume on the helper instance, failing when the command
    /// cannot be run or exits with anything other than 0.
    fn format_volume(
        &self,
        networking: &InstanceNetworking,
        volume_id: &str,
    ) -> Result<(), InitError<B::Error>> {
        let output = self
            .syncer
            .run_remote_raw_with_env(networking, &format_command(volume_id), self.env.as_ref())
            .map_err(|err| {
                let failure = format_spawn_failure(err);
                InitError::Format {
                    message: failure.message,
                    source: failure.source,
                }
            })?;

        if output.exit_code == Some(0) {
            return Ok(());
        }

        Err(InitError::Format {
            message: format_failure_message(&output),
            source: None,
        })
    }
}

/// Takes the completed outcome the success teardown stored.
///
/// The scope's success path always runs the success teardown, which stores the
/// outcome before returning; a missing value means the policy and the scope
/// disagreed, and that is reported rather than panicking.
fn take_completed<BackendError>(
    outcome: &Mutex<TeardownOutcome>,
) -> Result<InitOutcome, InitError<BackendError>>
where
    BackendError: std::error::Error + 'static,
{
    let completed = outcome
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .completed
        .take();
    completed.ok_or_else(|| {
        InitError::Ledger(String::from(
            "the init scope completed without a teardown outcome",
        ))
    })
}

/// Takes the cleanup outcome the failure teardown stored.
///
/// A resolved work failure always runs the failure teardown. If it somehow did
/// not, the interrupted outcome is the safe report: it claims no verification
/// and keeps the journal's recovery guidance.
fn take_cleanup_outcome(outcome: &Mutex<TeardownOutcome>) -> CleanupOutcome {
    outcome
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .cleanup
        .take()
        .unwrap_or(CleanupOutcome::Interrupted)
}

#[cfg(test)]
mod tests;
