//! Run-time policy for `mriya run`.
//!
//! The policy carries the finite budget a run may spend between the first
//! allocation request and workload completion. The budget is resolved from the
//! command line, the environment, and the selected configuration file in that
//! order, with a one-hour default. Validation happens before the binary
//! contacts a provider, so a zero or unrepresentable value costs nothing.

use std::time::{Duration, Instant};

use mockable::{DefaultEnv, Env};
use ortho_config::{ConfigDiscovery, SharedEnvSource, process_env_source};
use thiserror::Error;

/// Environment variable that overrides the configured run timeout.
pub const RUN_TIMEOUT_ENV: &str = "MRIYA_RUN_TIMEOUT_SECONDS";

/// CLI flag that overrides the environment and configuration file.
pub const RUN_TIMEOUT_FLAG: &str = "--timeout-seconds";

/// Default run timeout: one hour.
pub const DEFAULT_RUN_TIMEOUT_SECONDS: u64 = 3600;

/// Separate budget for teardown after a run stops or completes.
pub const TEARDOWN_BUDGET_SECONDS: u64 = 120;

/// Discovery settings shared with the configuration loaders.
const APP_NAME: &str = "mriya";
/// Selector variable naming an explicit configuration file.
const CONFIG_ENV_VAR: &str = "MRIYA_CONFIG_PATH";
/// Canonical configuration file name.
const CONFIG_FILE_NAME: &str = "mriya.toml";
/// Hidden configuration file name.
const DOTFILE_NAME: &str = ".mriya.toml";
/// Project configuration file name.
const PROJECT_FILE_NAME: &str = "mriya.toml";

/// A validated, positive, representable run timeout.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RunTimeout {
    /// Validated duration.
    duration: Duration,
}

impl RunTimeout {
    /// Builds a timeout from a whole number of seconds.
    ///
    /// Rejects zero and any value that cannot be represented as an instant
    /// offset, so a deadline can always be computed.
    ///
    /// # Parameters
    ///
    /// - `seconds`: positive number of seconds the run may spend.
    ///
    /// # Returns
    ///
    /// A validated timeout carrying that duration.
    ///
    /// # Errors
    ///
    /// Returns [`RunTimeoutError::Zero`] for zero and
    /// [`RunTimeoutError::Unrepresentable`] when the duration cannot be added
    /// to the current instant.
    ///
    /// # Examples
    ///
    /// ```
    /// use mriya::RunTimeout;
    ///
    /// let timeout = RunTimeout::from_seconds(60).expect("one minute is valid");
    /// assert_eq!(timeout.as_duration().as_secs(), 60);
    /// assert!(RunTimeout::from_seconds(0).is_err());
    /// ```
    pub fn from_seconds(seconds: u64) -> Result<Self, RunTimeoutError> {
        if seconds == 0 {
            return Err(RunTimeoutError::Zero);
        }
        let duration = Duration::from_secs(seconds);
        if Instant::now().checked_add(duration).is_none() {
            return Err(RunTimeoutError::Unrepresentable);
        }
        Ok(Self { duration })
    }

    /// Returns the default one-hour timeout.
    ///
    /// # Returns
    ///
    /// A timeout of one hour.
    #[must_use]
    pub const fn default_timeout() -> Self {
        Self {
            duration: Duration::from_secs(DEFAULT_RUN_TIMEOUT_SECONDS),
        }
    }

    /// Returns the validated duration.
    ///
    /// # Returns
    ///
    /// The validated timeout as a standard duration.
    #[must_use]
    pub const fn as_duration(self) -> Duration { self.duration }

    /// Returns the absolute deadline `now + timeout`, failing when the sum
    /// cannot be represented.
    ///
    /// # Parameters
    ///
    /// - `now`: starting instant to advance by this timeout.
    ///
    /// # Returns
    ///
    /// The absolute deadline `now + timeout`.
    ///
    /// # Errors
    ///
    /// Returns [`RunTimeoutError::Unrepresentable`] when the current instant
    /// cannot be advanced by the timeout.
    pub fn deadline_from(self, now: Instant) -> Result<Instant, RunTimeoutError> {
        now.checked_add(self.duration)
            .ok_or(RunTimeoutError::Unrepresentable)
    }

    /// Returns the absolute Tokio-clock deadline `now + timeout`.
    ///
    /// Run-control deadlines are observed by Tokio timers, so the CLI
    /// constructs its budget on that clock and paused test runtimes see the
    /// same expiry as a real run.
    ///
    /// # Parameters
    ///
    /// - `now`: starting instant to advance by this timeout.
    ///
    /// # Returns
    ///
    /// The absolute deadline `now + timeout`.
    ///
    /// # Errors
    ///
    /// Returns [`RunTimeoutError::Unrepresentable`] when the current instant
    /// cannot be advanced by the timeout.
    pub fn deadline_from_tokio(
        self,
        now: tokio::time::Instant,
    ) -> Result<tokio::time::Instant, RunTimeoutError> {
        now.checked_add(self.duration)
            .ok_or(RunTimeoutError::Unrepresentable)
    }
}

/// Why a run timeout could not be resolved or validated.
#[derive(Clone, Debug, Error, Eq, PartialEq)]
pub enum RunTimeoutError {
    /// The timeout was zero.
    #[error("run timeout must be greater than zero seconds")]
    Zero,
    /// The timeout is too large to represent as a deadline.
    #[error("run timeout is too large to represent")]
    Unrepresentable,
    /// A supplied timeout was not a non-negative integer.
    #[error("{origin} must be a positive integer number of seconds, got {value:?}")]
    InvalidValue {
        /// Source that supplied the invalid value.
        origin: &'static str,
        /// The value as supplied.
        value: String,
    },
    /// The selected configuration file could not be read or had an invalid
    /// `[run]` table.
    #[error("failed to load run timeout from configuration: {message}")]
    Config {
        /// Underlying diagnostic.
        message: String,
    },
}

/// Resolves the run timeout from the CLI value, environment, and selected
/// configuration file, in that order of precedence.
///
/// The named environment read uses `env`, while configuration-file discovery
/// still consumes `discovery_env`. The file setting is `[run].timeout_seconds`;
/// root-level keys and other tables are ignored. The default is one hour.
///
/// # Parameters
///
/// - `cli_timeout`: optional `--timeout-seconds` value; wins when present.
/// - `env`: environment source for `MRIYA_RUN_TIMEOUT_SECONDS`.
/// - `discovery_env`: environment source used by configuration discovery.
///
/// # Returns
///
/// The validated timeout to apply to the run.
///
/// # Errors
///
/// Returns [`RunTimeoutError`] when a supplied value is invalid or the
/// configuration file cannot be loaded.
///
/// # Examples
///
/// ```
/// use std::sync::Arc;
///
/// use mriya::RunTimeout;
/// use ortho_config::MapEnv;
///
/// let discovery = Arc::new(MapEnv::new());
/// let timeout = mriya::load_run_timeout(Some("120"), &mockable::DefaultEnv, discovery)
///     .expect("the value is valid");
/// assert_eq!(timeout.as_duration().as_secs(), 120);
/// ```
pub fn load_run_timeout(
    cli_timeout: Option<&str>,
    env: &impl Env,
    discovery_env: SharedEnvSource,
) -> Result<RunTimeout, RunTimeoutError> {
    if cli_timeout.is_some() {
        return resolve_run_timeout(cli_timeout, None, None);
    }
    let environment = read_environment_timeout(env)?;
    if environment.is_some() {
        return resolve_run_timeout(None, environment, None);
    }
    let discovery = ConfigDiscovery::builder(APP_NAME)
        .env_var(CONFIG_ENV_VAR)
        .config_file_name(CONFIG_FILE_NAME)
        .dotfile_name(DOTFILE_NAME)
        .project_file_name(PROJECT_FILE_NAME)
        .env_source(discovery_env)
        .build();
    let file = file_timeout_seconds(&discovery)?;
    resolve_run_timeout(None, environment, file)
}

/// Reads the timeout supplied by `MRIYA_RUN_TIMEOUT_SECONDS`, if any.
fn read_environment_timeout(env: &impl Env) -> Result<Option<RunTimeout>, RunTimeoutError> {
    match env.raw(RUN_TIMEOUT_ENV) {
        Ok(value) => parse_optional_timeout(RUN_TIMEOUT_ENV, &value),
        Err(std::env::VarError::NotPresent) => Ok(None),
        Err(std::env::VarError::NotUnicode(value)) => Err(RunTimeoutError::InvalidValue {
            origin: RUN_TIMEOUT_ENV,
            value: value.to_string_lossy().into_owned(),
        }),
    }
}

/// Applies the timeout precedence rule to already-read sources.
///
/// The CLI value wins over the environment, which wins over the configuration
/// file; when none supplies a value the default one-hour budget applies. The
/// resolver is pure, so precedence and validation can be tested without an
/// environment or a configuration file.
///
/// # Parameters
///
/// - `cli`: optional `--timeout-seconds` value.
/// - `environment`: already-parsed environment timeout, if one was supplied.
/// - `file_seconds`: raw `[run].timeout_seconds` value from configuration.
///
/// # Returns
///
/// The validated timeout to apply to the run.
///
/// # Errors
///
/// Returns [`RunTimeoutError`] when a supplied value is invalid.
///
/// # Examples
///
/// ```
/// use mriya::{RunTimeout, resolve_run_timeout};
///
/// let timeout = resolve_run_timeout(Some("30"), None, Some(90)).expect("valid");
/// assert_eq!(timeout.as_duration().as_secs(), 30);
/// let from_file = resolve_run_timeout(None, None, Some(90)).expect("valid");
/// assert_eq!(from_file.as_duration().as_secs(), 90);
/// ```
pub fn resolve_run_timeout(
    cli_timeout: Option<&str>,
    environment: Option<RunTimeout>,
    file_seconds: Option<u64>,
) -> Result<RunTimeout, RunTimeoutError> {
    if let Some(value) = cli_timeout {
        return parse_supplied_timeout(RUN_TIMEOUT_FLAG, value);
    }
    if let Some(timeout) = environment {
        return Ok(timeout);
    }
    if let Some(seconds) = file_seconds {
        return RunTimeout::from_seconds(seconds);
    }
    Ok(RunTimeout::default_timeout())
}

/// Resolves the run timeout using the process environment.
///
/// Reads `MRIYA_RUN_TIMEOUT_SECONDS` and discovery settings through
/// [`DefaultEnv`] and the process environment source.
///
/// # Parameters
///
/// - `cli_timeout`: optional `--timeout-seconds` value; wins when present.
///
/// # Returns
///
/// The validated timeout to apply to the run.
///
/// # Errors
///
/// Returns the same failures as [`load_run_timeout`].
pub fn load_run_timeout_from_process(
    cli_timeout: Option<&str>,
) -> Result<RunTimeout, RunTimeoutError> {
    load_run_timeout(cli_timeout, &DefaultEnv, process_env_source())
}

/// Parses a required timeout value from `source`.
fn parse_supplied_timeout(
    source: &'static str,
    value: &str,
) -> Result<RunTimeout, RunTimeoutError> {
    let trimmed = value.trim();
    let seconds = trimmed
        .parse::<u64>()
        .map_err(|_| RunTimeoutError::InvalidValue {
            origin: source,
            value: value.to_owned(),
        })?;
    RunTimeout::from_seconds(seconds)
}

/// Parses an optional timeout value; blank values count as unset.
fn parse_optional_timeout(
    source: &'static str,
    value: &str,
) -> Result<Option<RunTimeout>, RunTimeoutError> {
    if value.trim().is_empty() {
        return Ok(None);
    }
    parse_supplied_timeout(source, value).map(Some)
}

/// Reads `[run].timeout_seconds` from the selected configuration file.
fn file_timeout_seconds(discovery: &ConfigDiscovery) -> Result<Option<u64>, RunTimeoutError> {
    let Some(figment) = discovery
        .load_first()
        .map_err(|error| RunTimeoutError::Config {
            message: error.to_string(),
        })?
    else {
        return Ok(None);
    };
    let root: serde_json::Value = figment.extract().map_err(|error| RunTimeoutError::Config {
        message: error.to_string(),
    })?;
    let Some(run) = root.get("run") else {
        return Ok(None);
    };
    let Some(table) = run.as_object() else {
        return Err(RunTimeoutError::Config {
            message: String::from("`[run]` must be a table"),
        });
    };
    let Some(value) = table.get("timeout_seconds") else {
        return Ok(None);
    };
    let Some(seconds) = value.as_u64() else {
        return Err(RunTimeoutError::Config {
            message: format!("`[run].timeout_seconds` must be a positive integer, got {value}"),
        });
    };
    Ok(Some(seconds))
}

#[cfg(test)]
#[path = "run_policy_tests.rs"]
mod tests;
