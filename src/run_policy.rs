//! Run-time policy for `mriya run`.
//!
//! The policy carries the finite budget a run may spend between the first
//! allocation request and workload completion. The budget is resolved from the
//! command line, the environment, and the selected configuration file in that
//! order, with a one-hour default. Validation happens before the binary
//! contacts a provider, so a zero or unrepresentable value costs nothing.

use std::{
    ffi::OsString,
    time::{Duration, Instant},
};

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
    #[must_use]
    pub const fn default_timeout() -> Self {
        Self {
            duration: Duration::from_secs(DEFAULT_RUN_TIMEOUT_SECONDS),
        }
    }

    /// Returns the validated duration.
    #[must_use]
    pub const fn as_duration(self) -> Duration { self.duration }

    /// Returns the absolute deadline `now + timeout`, failing when the sum
    /// cannot be represented.
    ///
    /// # Errors
    ///
    /// Returns [`RunTimeoutError::Unrepresentable`] when the current instant
    /// cannot be advanced by the timeout.
    pub fn deadline_from(self, now: Instant) -> Result<Instant, RunTimeoutError> {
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
/// The file setting is `[run].timeout_seconds`; root-level keys and other
/// tables are ignored. The default is one hour.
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
/// let env = Arc::new(MapEnv::new().with_var("MRIYA_RUN_TIMEOUT_SECONDS", "120"));
/// let timeout = mriya::load_run_timeout(None, env).expect("the value is valid");
/// assert_eq!(timeout.as_duration().as_secs(), 120);
/// ```
pub fn load_run_timeout(
    cli_timeout: Option<&str>,
    env: SharedEnvSource,
) -> Result<RunTimeout, RunTimeoutError> {
    if let Some(value) = cli_timeout {
        return parse_supplied_timeout(RUN_TIMEOUT_FLAG, value);
    }

    if let Some(value) = env.get(RUN_TIMEOUT_ENV)
        && let Some(parsed) = parse_optional_timeout(RUN_TIMEOUT_ENV, &value)?
    {
        return Ok(parsed);
    }

    let discovery = ConfigDiscovery::builder(APP_NAME)
        .env_var(CONFIG_ENV_VAR)
        .config_file_name(CONFIG_FILE_NAME)
        .dotfile_name(DOTFILE_NAME)
        .project_file_name(PROJECT_FILE_NAME)
        .env_source(env)
        .build();
    if let Some(seconds) = file_timeout_seconds(&discovery)? {
        return RunTimeout::from_seconds(seconds);
    }

    Ok(RunTimeout::default_timeout())
}

/// Resolves the run timeout using the process environment.
///
/// # Errors
///
/// Returns the same failures as [`load_run_timeout`].
pub fn load_run_timeout_from_process(
    cli_timeout: Option<&str>,
) -> Result<RunTimeout, RunTimeoutError> {
    load_run_timeout(cli_timeout, process_env_source())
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
    value: &OsString,
) -> Result<Option<RunTimeout>, RunTimeoutError> {
    let Some(text) = value.to_str() else {
        return Err(RunTimeoutError::InvalidValue {
            origin: source,
            value: value.to_string_lossy().into_owned(),
        });
    };
    if text.trim().is_empty() {
        return Ok(None);
    }
    parse_supplied_timeout(source, text).map(Some)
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
mod tests {
    //! Unit tests for timeout validation and precedence.

    use std::sync::Arc;

    use camino::Utf8PathBuf;
    use cap_std::{ambient_authority, fs_utf8::Dir};
    use ortho_config::MapEnv;
    use tempfile::TempDir;

    use super::*;

    /// Builds an isolated environment and working directory.
    fn fixture(vars: &[(&str, &str)]) -> (TempDir, SharedEnvSource) {
        let temp = TempDir::new().expect("tempdir");
        let root = Utf8PathBuf::from_path_buf(temp.path().to_path_buf()).expect("utf8 tempdir");
        let home = root.join("home");
        Dir::create_ambient_dir_all(&home, ambient_authority()).expect("create home");
        let mut map = MapEnv::new().with_current_dir(root.as_std_path());
        map = map.with_var("HOME", home.as_str());
        map = map.with_var("XDG_CONFIG_HOME", home.as_str());
        map = map.with_var("XDG_CONFIG_DIRS", home.as_str());
        map = map.with_var("MRIYA_CONFIG_PATH", "");
        for (key, value) in vars {
            map = map.with_var(*key, *value);
        }
        (temp, Arc::new(map))
    }

    /// Writes a file into the fixture root.
    fn write(root: &TempDir, name: &str, contents: &str) {
        let path =
            Utf8PathBuf::from_path_buf(root.path().to_path_buf()).expect("utf8 tempdir path");
        let dir = Dir::open_ambient_dir(path, ambient_authority()).expect("open root");
        dir.write(name, contents).expect("write file");
    }

    #[test]
    fn default_timeout_is_one_hour() {
        let (_temp, env) = fixture(&[]);
        let timeout = load_run_timeout(None, env).expect("default is valid");
        assert_eq!(timeout.as_duration().as_secs(), 3600);
    }

    #[test]
    fn file_section_supplies_timeout() {
        let (temp, env) = fixture(&[]);
        write(&temp, "mriya.toml", "[run]\ntimeout_seconds = 90\n");
        let timeout = load_run_timeout(None, env).expect("file value is valid");
        assert_eq!(timeout.as_duration().as_secs(), 90);
    }

    #[test]
    fn root_level_timeout_key_is_ignored() {
        let (temp, env) = fixture(&[]);
        write(&temp, "mriya.toml", "timeout_seconds = 90\n");
        let timeout = load_run_timeout(None, env).expect("root key is ignored");
        assert_eq!(timeout.as_duration().as_secs(), 3600);
    }

    #[test]
    fn environment_overrides_file() {
        let (temp, env) = fixture(&[("MRIYA_RUN_TIMEOUT_SECONDS", "120")]);
        write(&temp, "mriya.toml", "[run]\ntimeout_seconds = 90\n");
        let timeout = load_run_timeout(None, env).expect("env wins");
        assert_eq!(timeout.as_duration().as_secs(), 120);
    }

    #[test]
    fn cli_overrides_environment() {
        let (temp, env) = fixture(&[("MRIYA_RUN_TIMEOUT_SECONDS", "120")]);
        write(&temp, "mriya.toml", "[run]\ntimeout_seconds = 90\n");
        let timeout = load_run_timeout(Some("45"), env).expect("cli wins");
        assert_eq!(timeout.as_duration().as_secs(), 45);
    }

    #[test]
    fn zero_and_unparsable_values_are_rejected() {
        assert_eq!(RunTimeout::from_seconds(0), Err(RunTimeoutError::Zero));
        assert!(matches!(
            load_run_timeout(Some("0"), fixture(&[]).1),
            Err(RunTimeoutError::Zero)
        ));
        assert!(matches!(
            load_run_timeout(Some("abc"), fixture(&[]).1),
            Err(RunTimeoutError::InvalidValue { .. })
        ));
        assert!(matches!(
            load_run_timeout(Some(""), fixture(&[]).1),
            Err(RunTimeoutError::InvalidValue { .. })
        ));
    }

    #[test]
    fn blank_environment_value_falls_through_to_file() {
        let (temp, env) = fixture(&[("MRIYA_RUN_TIMEOUT_SECONDS", "   ")]);
        write(&temp, "mriya.toml", "[run]\ntimeout_seconds = 90\n");
        let timeout = load_run_timeout(None, env).expect("file applies");
        assert_eq!(timeout.as_duration().as_secs(), 90);
    }

    #[test]
    fn invalid_file_value_is_rejected() {
        let (zero_temp, zero_env) = fixture(&[]);
        write(&zero_temp, "mriya.toml", "[run]\ntimeout_seconds = 0\n");
        assert!(matches!(
            load_run_timeout(None, zero_env),
            Err(RunTimeoutError::Zero)
        ));

        let (bad_temp, bad_env) = fixture(&[]);
        write(
            &bad_temp,
            "mriya.toml",
            "[run]\ntimeout_seconds = \"nope\"\n",
        );
        assert!(matches!(
            load_run_timeout(None, bad_env),
            Err(RunTimeoutError::Config { .. })
        ));
    }
}
