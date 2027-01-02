//! Scaleway test-resource janitor.
//!
//! The janitor is designed for integration tests that provision real cloud
//! resources. It identifies resources belonging to a specific test run via a
//! unique tag (`mriya-test-run-<id>`) and deletes them, failing if anything
//! remains afterwards.

use std::fmt;

use thiserror::Error;

use crate::{
    provenance::{Clock, SYSTEM_CLOCK},
    sync::{CommandRunner, ProcessCommandRunner, SyncError},
};

mod config;
mod expired;
mod scw;
mod sweep;
pub mod types;
pub use config::JanitorConfig;
pub use types::{ScwServer, ScwVolume};

/// Environment variable used by test harnesses to identify a test run.
pub const TEST_RUN_ID_ENV: &str = "MRIYA_TEST_RUN_ID";

/// Prefix used for test run tags applied to Scaleway resources.
pub const TEST_RUN_TAG_PREFIX: &str = "mriya-test-run-";

/// Prefix of the tag naming the run that owns an instance.
pub const RUN_TAG_PREFIX: &str = "mriya-run-";

/// Prefix of the tag carrying the Unix second after which an instance may be
/// swept.
pub const EXPIRY_TAG_PREFIX: &str = "mriya-expires-";

/// Grace period between the local deadline and the provider expiry tag.
///
/// The tag is the backstop for a process that died, so it must not fire while
/// the process is still tearing itself down: a sweep that raced the normal
/// teardown could delete a server mid-delete or report a resource that was
/// about to disappear. Ten minutes keeps the local path well ahead of the
/// sweep while still bounding a leaked instance.
pub const EXPIRY_TAG_GRACE_SECONDS: u64 = 10 * 60;

/// Default Scaleway CLI binary name.
pub const DEFAULT_SCW_BIN: &str = "scw";

/// Scaleway resource type for janitor operations.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
enum ResourceType {
    /// Instance servers.
    Servers,
    /// Block storage volumes.
    Volumes,
    /// Instance (local) volumes.
    LocalVolumes,
}

impl ResourceType {
    /// Returns the resource name used in scw CLI commands and JSON parsing.
    const fn as_str(self) -> &'static str {
        match self {
            Self::Servers => "servers",
            Self::Volumes | Self::LocalVolumes => "volumes",
        }
    }
}

/// Summary of janitor work.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct SweepSummary {
    /// Number of servers the expired sweep matched.
    pub matched_servers: usize,
    /// Number of servers deleted during the sweep.
    pub deleted_servers: usize,
    /// Number of Block Storage volumes deleted during the sweep.
    pub deleted_volumes: usize,
    /// Number of volumes the sweep matched, deleted or reported.
    pub matched_volumes: usize,
    /// Number of matched servers skipped because a volume could not be
    /// detached.
    pub skipped_servers: usize,
    /// Whether this was a dry run, so nothing was deleted.
    pub dry_run: bool,
}

/// Errors returned by the janitor.
#[derive(Clone, Debug, Error, Eq, PartialEq)]
pub enum JanitorError {
    /// Raised when configuration is missing required values.
    #[error("missing {field}")]
    InvalidConfig {
        /// Name of the missing or invalid field.
        field: String,
    },
    /// Raised when `scw` returns a non-zero exit status.
    #[error("{program} exited with status {status_text}: {stderr}")]
    CommandFailure {
        /// Program that failed (typically `scw`).
        program: String,
        /// Exit status reported by the OS.
        status: Option<i32>,
        /// Human readable representation of the exit status.
        status_text: String,
        /// Stderr captured from the command.
        stderr: String,
    },
    /// Raised when the system clock cannot be read.
    #[error("the system clock is unavailable: {message}")]
    Clock {
        /// Underlying clock failure.
        message: String,
    },
    /// Raised when JSON output from the CLI cannot be parsed.
    #[error("failed to parse {resource} output: {message}")]
    Parse {
        /// Resource type being parsed (for example `servers`).
        resource: String,
        /// Parser error message.
        message: String,
    },
    /// Raised when a known resource could not be deleted.
    #[error("failed to delete resources {resource_ids:?}: {message}")]
    DeleteFailed {
        /// Every known identifier that could not be verified gone.
        resource_ids: Vec<String>,
        /// Why the deletion failed.
        message: String,
    },
    /// Raised when resources remain after the sweep.
    #[error("resources remain after janitor sweep: {message}")]
    NotClean {
        /// Every identifier that remains.
        resource_ids: Vec<String>,
        /// Human-readable description of what remains.
        message: String,
    },
    /// Raised when command execution fails.
    #[error(transparent)]
    Runner(#[from] SyncError),
}

/// Deletes test-run-tagged Scaleway resources by shelling out to `scw`.
pub struct Janitor<R: CommandRunner> {
    /// Project, test-run tag, and `scw` binary to use.
    config: JanitorConfig,
    /// Executes the `scw` commands; replaceable so tests can script outputs.
    runner: R,
    /// Wall-clock source for expiry comparisons.
    clock: &'static dyn Clock,
}

impl<R: CommandRunner + fmt::Debug> fmt::Debug for Janitor<R> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("Janitor")
            .field("config", &self.config)
            .field("runner", &self.runner)
            .finish_non_exhaustive()
    }
}

impl Janitor<ProcessCommandRunner> {
    /// Creates a janitor wired to the real process runner and system clock.
    #[must_use]
    pub fn with_process_runner(config: JanitorConfig) -> Self {
        Self::new(config, ProcessCommandRunner)
    }
}

impl<R: CommandRunner> Janitor<R> {
    /// Creates a new janitor using the provided configuration and runner.
    ///
    /// The sweep uses the process-wide system clock. Use
    /// [`Janitor::with_clock`] to supply a fixed clock in tests.
    #[must_use]
    pub fn new(config: JanitorConfig, runner: R) -> Self {
        Self {
            config,
            runner,
            clock: &SYSTEM_CLOCK,
        }
    }

    /// Replaces the wall clock used by an expired sweep.
    #[must_use]
    pub const fn with_clock(mut self, clock: &'static dyn Clock) -> Self {
        self.clock = clock;
        self
    }

    /// Performs a sweep and returns how many resources were deleted.
    ///
    /// With `--expired` configured, the expiry-tag sweep runs and reports the
    /// matched, deleted and skipped counts of both resource kinds. Otherwise
    /// the test-run sweep deletes servers and Block Storage volumes carrying
    /// the run tag. The command fails if any tagged resources remain.
    ///
    /// # Errors
    ///
    /// Returns [`JanitorError`] when `scw` fails, output cannot be parsed, or
    /// resources remain after deletion attempts.
    pub fn sweep(&self) -> Result<SweepSummary, JanitorError> {
        if self.config.expired {
            return self.sweep_expired();
        }
        self.sweep_test_run()
    }
}

/// Reports whether `tags` contains `tag` exactly.
fn has_tag(tags: &[String], tag: &str) -> bool { tags.iter().any(|existing| existing == tag) }

#[cfg(test)]
mod expired_dry_run_tests;
#[cfg(test)]
mod expired_residual_tests;
#[cfg(test)]
mod expired_retry_tests;
#[cfg(test)]
mod expired_tests;
#[cfg(test)]
mod expired_tests_support;
#[cfg(test)]
mod tests;
