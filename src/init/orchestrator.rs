//! Init orchestration: guarded creation, formatting and ownership-safe cleanup.

use std::{fmt::Display, sync::Arc};

use mockable::{DefaultEnv, Env};

use super::{
    error::InitError,
    format::{FormatFailure, format_spawn_failure},
    guards::{refuse_environment_source, refuse_file_source},
    request::InitRequest,
};
use crate::{
    backend::{Backend, InstanceNetworking},
    cache_device,
    config_store::{ConfigStoreError, ConfigWriter},
    provisioning::ProvisioningReporter,
    readiness::AccessReadiness,
    sync::{CommandRunner, Syncer},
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
pub struct InitOrchestrator<B, R: CommandRunner, W> {
    /// Backend that creates the volume and manages the helper instance.
    ///
    /// The orchestrator owns exactly the volume it created. A later failure
    /// tears the formatter down and deletes that volume, never a previously
    /// configured ID. If deletion fails, the error names the volume and the
    /// `scw block volume delete` command for manual recovery.
    pub(super) backend: B,
    /// Runs the format command on the helper instance over SSH.
    pub(super) syncer: Syncer<R>,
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

/// Classifies a non-success format report, keeping its typed variant.
///
/// The formatter's stderr is appended only for a failed `mkfs.ext4`; a
/// refusal such as `root-disk` must keep the variant `format_error` maps to a
/// dedicated `InitError`.
fn classify_format_failure(report: cache_device::CacheDeviceReport, stderr: &str) -> FormatFailure {
    if report.status() == &cache_device::CacheDeviceStatus::FormatFailed && !stderr.is_empty() {
        return FormatFailure::Protocol {
            message: format!("format failed: {}; stderr: {stderr}", report.describe()),
        };
    }
    FormatFailure::Report(report)
}

impl<B, R: CommandRunner, W> InitOrchestrator<B, R, W> {
    /// Returns the backend that owns the volume and formatter lifecycle.
    pub(super) const fn backend(&self) -> &B { &self.backend }
}

impl<B, R, W> InitOrchestrator<B, R, W>
where
    B: Backend + VolumeBackend,
    B::Error: Display + Send + Sync + std::error::Error + 'static,
    R: CommandRunner,
    W: ConfigWriter,
{
    /// Creates a new init orchestrator.
    ///
    /// # Parameters
    ///
    /// - `backend`: creates, attaches and tears down the volume and formatter.
    /// - `syncer`: runs the format command on the formatter over SSH.
    /// - `config_writer`: reads and records the configured volume ID.
    ///
    /// # Returns
    ///
    /// An orchestrator that owns exactly the volume it creates.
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
            return Err(InitError::Config(
                ConfigStoreError::VolumeAlreadyConfigured {
                    volume_id: existing.to_owned(),
                },
            ));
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

    /// Formats the new volume through the guarded cache-device script.
    ///
    /// The script identifies the device by its `volume-<uuid>` serial, refuses
    /// the root disk and any ancestor, refuses a device that already carries a
    /// filesystem signature, labels the new ext4 filesystem and flushes it.
    /// The single status line is parsed rather than trusting the exit code.
    pub(super) fn format_volume(
        &self,
        networking: &InstanceNetworking,
        volume_id: &str,
    ) -> Result<(), FormatFailure> {
        let script = cache_device::format_script(volume_id);
        let output = self
            .syncer
            .run_remote_raw_with_env(networking, &script, self.env.as_ref())
            .map_err(format_spawn_failure)?;

        let report = cache_device::parse_report(&output.stdout).map_err(|error| {
            FormatFailure::Protocol {
                message: format!(
                    "format script produced no usable status: {error}; stderr: {}",
                    output.stderr.trim()
                ),
            }
        })?;

        // Only the formatter's own success token proves a format happened; a
        // verified or unmounted record would come from a different script and
        // must not be accepted here.
        if report.status() == &cache_device::CacheDeviceStatus::Formatted {
            return Ok(());
        }
        Err(classify_format_failure(report, output.stderr.trim()))
    }
}

#[cfg(test)]
mod tests {
    //! Unit tests for the formatter failure classifier.

    use super::*;
    use crate::cache_device::{CacheDeviceStatus, parse_report};

    #[test]
    fn a_refusal_keeps_its_variant_when_stderr_is_present() {
        let report = parse_report("MRIYA_CACHE_STATUS=root-disk\n").expect("status parses");
        let failure = classify_format_failure(report, "mkfs diagnostic");
        assert!(matches!(
            failure,
            FormatFailure::Report(ref kept) if kept.status() == &CacheDeviceStatus::RootDisk
        ));
    }

    #[test]
    fn a_failed_format_includes_stderr() {
        let report = parse_report("MRIYA_CACHE_STATUS=format-failed DEVICE=/dev/sdb\n")
            .expect("status parses");
        let failure = classify_format_failure(report, "write error at block 7");
        let FormatFailure::Protocol { message } = failure else {
            panic!("a failed format should carry its diagnostic");
        };
        assert!(message.contains("write error at block 7"), "{message}");
    }
}
