//! Init orchestration: guarded creation, formatting and ownership-safe cleanup.

use std::{fmt::Display, sync::Arc};

use mockable::{DefaultEnv, Env};

use super::{
    config_port::{ConfigWriter, VolumeConfigError},
    error::InitError,
    guards::{refuse_environment_source, refuse_file_source},
    guest::GuestFormatter,
    request::InitRequest,
};
use crate::{
    backend::Backend,
    provisioning::ProvisioningReporter,
    readiness::AccessReadiness,
    volume::VolumeBackend,
};

/// Outcome returned after successfully preparing a cache volume.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct InitOutcome {
    /// Identifier of the newly created volume.
    pub volume_id: String,
    /// Configuration file path that was updated.
    pub config_path: camino::Utf8PathBuf,
    /// Warning to show the user, such as an environment ID that will override
    /// the newly written file value.
    pub warning: Option<String>,
}

/// Coordinates volume creation, formatting, and configuration updates.
pub struct InitOrchestrator<B, G: GuestFormatter, W> {
    /// Backend that creates the volume and manages the helper instance.
    ///
    /// The orchestrator owns exactly the volume it created, never a previously
    /// configured ID. On a later failure it attempts to tear the formatter down
    /// and delete that volume, but does not guarantee cleanup: a failed detach
    /// retains both the formatter and the volume so the cache is not lost, and
    /// an unconfirmed configuration write retains the volume because the file
    /// may already name it. When deletion is attempted and fails, the error
    /// names the volume and the `scw block volume delete` command for manual
    /// recovery.
    pub(super) backend: B,
    /// Waits for authenticated SSH and formats the volume on the helper.
    pub(super) guest: G,
    /// Records the new volume ID in the configuration file.
    pub(super) config_writer: W,
    /// Optional sink for the boot plan and the created allocation.
    pub(super) reporter: Option<Arc<dyn ProvisioningReporter>>,
    /// Policy governing the authenticated SSH readiness gate.
    ///
    /// Formatting runs over SSH, so the helper instance is not usable until
    /// the configured user can authenticate, not merely until its port opens.
    pub(super) access_readiness: AccessReadiness,
    /// Environment used for identity expansion.
    pub(super) env: Box<dyn Env>,
}

impl<B, G: GuestFormatter, W> InitOrchestrator<B, G, W> {
    /// Returns the backend that owns the volume and formatter lifecycle.
    pub(super) const fn backend(&self) -> &B { &self.backend }
}

impl<B, G, W> InitOrchestrator<B, G, W>
where
    B: Backend + VolumeBackend,
    B::Error: Display + Send + Sync + std::error::Error + 'static,
    G: GuestFormatter,
    W: ConfigWriter,
{
    /// Creates a new init orchestrator.
    ///
    /// # Parameters
    ///
    /// - `backend`: creates, attaches and tears down the volume and formatter.
    /// - `guest`: waits for authenticated SSH and formats the volume on the helper.
    /// - `config_writer`: reads and records the configured volume ID.
    ///
    /// # Returns
    ///
    /// An orchestrator that owns exactly the volume it creates.
    #[must_use]
    pub fn new(backend: B, guest: G, config_writer: W) -> Self {
        Self {
            backend,
            guest,
            config_writer,
            reporter: None,
            access_readiness: AccessReadiness::default(),
            env: Box::new(DefaultEnv),
        }
    }

    /// Overrides the authenticated SSH readiness policy.
    ///
    /// The default probes every five seconds for up to 300 seconds, matching
    /// the Scaleway backend's TCP readiness settings. A shorter policy is
    /// primarily useful in tests that need the gate to give up quickly.
    ///
    /// # Parameters
    ///
    /// - `readiness`: policy replacing the configured SSH readiness gate.
    ///
    /// # Returns
    ///
    /// The orchestrator using `readiness`.
    #[must_use]
    pub const fn with_ssh_readiness_policy(mut self, readiness: AccessReadiness) -> Self {
        self.access_readiness = readiness;
        self
    }

    /// Injects the environment used for `~/` identity expansion.
    ///
    /// Production constructors use [`DefaultEnv`]; tests and embedding callers
    /// can install a fixed environment so no process-wide `HOME` is read.
    ///
    /// # Parameters
    ///
    /// - `env`: environment replacing the default process environment used for identity expansion.
    ///
    /// # Returns
    ///
    /// The orchestrator using `env`.
    #[must_use]
    pub fn with_env(mut self, env: impl Env + 'static) -> Self {
        self.env = Box::new(env);
        self
    }

    /// Installs a reporter for the boot plan and the created allocation.
    ///
    /// The reported boot disk is the helper instance's, not the cache volume
    /// this command formats. For example, wiring a
    /// [`crate::provisioning::StderrReporter`] makes `mriya init` state the
    /// helper's boot disk before it creates the cache volume.
    ///
    /// # Parameters
    ///
    /// - `reporter`: shared reporter replacing any previously installed reporter for the boot plan
    ///   and created allocation.
    ///
    /// # Returns
    ///
    /// The orchestrator using `reporter`.
    #[must_use]
    pub fn with_reporter(mut self, reporter: Arc<dyn ProvisioningReporter>) -> Self {
        self.reporter = Some(reporter);
        self
    }

    /// Executes the cache volume preparation workflow.
    ///
    /// # Parameters
    ///
    /// - `request`: volume, instance and overwrite settings.
    ///
    /// # Returns
    ///
    /// The new volume ID, the configuration path and an optional warning when
    /// the environment still overrides the recorded value. Success means the
    /// formatter is gone and the new ID is written.
    ///
    /// # Errors
    ///
    /// Returns [`InitError`] when volume creation, formatting, teardown, or
    /// configuration updates fail. On a platform without advisory file locks,
    /// `--force` is refused before any resource is allocated because the
    /// checked write cannot be serialized there.
    pub async fn execute(&self, request: &InitRequest) -> Result<InitOutcome, InitError<B::Error>> {
        let file_volume_id = self.config_writer.current_volume_id()?;
        Self::ensure_configurable(request, file_volume_id.as_deref())?;
        self.config_writer.preflight_write()?;
        if request.overwrite_existing_volume_id {
            self.ensure_replaceable(request, file_volume_id.as_deref())
                .await?;
        }

        self.report_boot_plan(request).await?;

        let volume = self.create_ready_volume(request).await?;

        let handle = self.provision_formatter(request, &volume).await?;
        self.teardown_formatter(&handle, &volume).await?;

        let config_path = self
            .write_volume_id(&volume, request, file_volume_id.as_deref())
            .await?;
        let warning = Self::environment_override_warning(&volume, request);

        Ok(InitOutcome {
            volume_id: volume.id,
            config_path,
            warning,
        })
    }

    /// Fails before creating anything when an effective volume ID is already
    /// configured and overwriting was not requested, or when `--force` cannot
    /// be serialized on this platform.
    ///
    /// The effective value includes `SCW_DEFAULT_VOLUME_ID`, which `mriya run`
    /// prefers over the file, so creating a new volume while it is set would
    /// silently leave the new cache unused.
    fn ensure_configurable(
        request: &InitRequest,
        file_volume_id: Option<&str>,
    ) -> Result<(), InitError<B::Error>> {
        refuse_environment_source(request)?;
        refuse_file_source(request)?;
        Self::ensure_forced_write_supported(request)?;
        if request.overwrite_existing_volume_id {
            return Ok(());
        }
        if let Some(existing) = file_volume_id {
            return Err(InitError::Config(VolumeConfigError::AlreadyConfigured {
                volume_id: existing.to_owned(),
            }));
        }
        Ok(())
    }

    /// Refuses a forced write where the store cannot serialize it.
    ///
    /// The forced write compares the file value with the value the caller
    /// checked and publishes only under an advisory lock. A platform without
    /// that lock refuses the write, so accepting `--force` here would allocate
    /// the volume and formatter only to fail the final configuration update;
    /// refusing before allocation keeps the command from leaking resources.
    const fn ensure_forced_write_supported(
        request: &InitRequest,
    ) -> Result<(), InitError<B::Error>> {
        if cfg!(not(unix)) && request.overwrite_existing_volume_id {
            return Err(InitError::ForcedWriteUnsupported);
        }
        Ok(())
    }
}
