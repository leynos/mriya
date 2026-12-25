//! External dependencies supplied to the CLI command workflows.
//!
//! The command workflows take their environment, clocks, run-identifier source,
//! signal handle and configuration loader through one small struct, so a test
//! can supply fixed values and prove the workflow reads nothing ambient. The
//! composition entry points in `run` and `compare` build the production seams.

use std::sync::Arc;

use camino::Utf8PathBuf;
use mriya::{
    Cancellation,
    MonotonicClock,
    ScalewayConfig,
    SyncConfig,
    SystemMonotonicClock,
    provenance::{Clock, RunIdSource},
};

use crate::CliError;

/// Loads the configuration files and working directory a command needs.
///
/// Keeping these reads behind a trait lets the command workflow run against a
/// fixed configuration and directory in a test, without touching the process
/// environment or the filesystem.
pub(crate) trait ConfigLoader: Send + Sync {
    /// Loads the Scaleway configuration from its layered sources.
    fn scaleway(&self) -> Result<ScalewayConfig, CliError>;

    /// Loads the synchronization configuration from its layered sources.
    fn sync(&self) -> Result<SyncConfig, CliError>;

    /// Returns the current working directory as a UTF-8 path.
    fn current_directory(&self) -> Result<Utf8PathBuf, CliError>;
}

/// The production configuration loader, reading the process environment.
pub(crate) struct SystemConfigLoader;

impl ConfigLoader for SystemConfigLoader {
    fn scaleway(&self) -> Result<ScalewayConfig, CliError> {
        ScalewayConfig::load_without_cli_args().map_err(|err| CliError::Config(err.to_string()))
    }

    fn sync(&self) -> Result<SyncConfig, CliError> {
        SyncConfig::load_without_cli_args().map_err(|err| CliError::Config(err.to_string()))
    }

    fn current_directory(&self) -> Result<Utf8PathBuf, CliError> {
        let cwd = std::env::current_dir().map_err(|err| CliError::Config(err.to_string()))?;
        Utf8PathBuf::from_path_buf(cwd).map_err(|path| CliError::Config(path.display().to_string()))
    }
}

/// The production configuration loader, usable where a `'static` reference is
/// needed.
static SYSTEM_CONFIG_LOADER: SystemConfigLoader = SystemConfigLoader;

/// The process-wide dependencies a command workflow reads.
pub(crate) struct CliSeams<'a> {
    /// Environment used for configuration expansion and identity lookups.
    pub(crate) env: Arc<dyn mockable::Env>,
    /// Wall-clock source for timestamps and expiry.
    pub(crate) clock: &'static dyn Clock,
    /// Source of run identifiers.
    pub(crate) run_ids: &'static dyn RunIdSource,
    /// Monotonic source for the run gate.
    pub(crate) monotonic: Arc<dyn MonotonicClock>,
    /// Cancellation flag the signal listener marks.
    pub(crate) signals: Cancellation,
    /// Configuration and working-directory loader.
    pub(crate) config: &'a dyn ConfigLoader,
}

impl CliSeams<'_> {
    /// Builds the production seams with `signals` already installed.
    ///
    /// The composition entry point creates the cancellation flag, installs the
    /// signal listener once, and passes the same flag here so the workflow and
    /// the gate share it.
    pub(crate) fn production(signals: Cancellation) -> Self {
        Self {
            env: Arc::new(mockable::DefaultEnv),
            clock: &mriya::provenance::SYSTEM_CLOCK,
            run_ids: &mriya::provenance::SYSTEM_RUN_IDS,
            monotonic: Arc::new(SystemMonotonicClock),
            signals,
            config: &SYSTEM_CONFIG_LOADER,
        }
    }
}
