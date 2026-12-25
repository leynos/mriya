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
    sync::{CommandOutput, CommandRunner, ProcessCommandRunner, SyncError},
};

mod config;
mod expired;
mod scw;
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

/// The list, delete and identifier operations for one resource kind.
struct TaggedOperations<T, R: CommandRunner> {
    /// Lists resources carrying the tag.
    list: fn(&Janitor<R>, &str) -> Result<Vec<T>, JanitorError>,
    /// Deletes one resource.
    delete: fn(&Janitor<R>, &T) -> Result<CommandOutput, JanitorError>,
    /// Returns the identifier an operator can act on.
    identifier: fn(&T) -> String,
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
    /// The sweep is ordered: servers are deleted first (waiting for deletion),
    /// then tagged volumes are deleted. The command fails if any tagged
    /// resources remain at the end.
    ///
    /// # Errors
    ///
    /// Returns [`JanitorError`] when `scw` fails, output cannot be parsed, or
    /// resources remain after deletion attempts.
    pub fn sweep(&self) -> Result<SweepSummary, JanitorError> {
        if self.config.expired {
            return self.sweep_expired();
        }
        let tag = self.config.test_run_tag();
        if self.config.dry_run {
            let servers = self.list_tagged_servers(&tag)?;
            // The listing still runs so a failing `scw` call surfaces, and its
            // length is reported so the dry run names matching volumes too.
            let volumes = self.list_tagged_volumes(&tag)?;
            return Ok(SweepSummary {
                matched_servers: servers.len(),
                matched_volumes: volumes.len(),
                dry_run: true,
                ..SweepSummary::default()
            });
        }

        let deleted_servers = self.delete_tagged(
            &tag,
            &TaggedOperations {
                list: Self::list_tagged_servers,
                delete: Self::delete_server,
                identifier: |server| format!("{}@{}", server.id, server.zone),
            },
        )?;
        let deleted_volumes = self.delete_tagged(
            &tag,
            &TaggedOperations {
                list: Self::list_tagged_volumes,
                delete: Self::delete_volume,
                identifier: |volume| format!("{}@{}", volume.id, volume.zone),
            },
        )?;
        self.ensure_no_remaining(&tag)?;

        Ok(SweepSummary {
            deleted_servers,
            deleted_volumes,
            ..SweepSummary::default()
        })
    }

    /// Returns every identifier a fresh listing still reports.
    fn remaining_ids<T>(&self, tag: &str, operations: &TaggedOperations<T, R>) -> Vec<String> {
        (operations.list)(self, tag).map_or_else(
            |_| Vec::new(),
            |items| items.iter().map(operations.identifier).collect(),
        )
    }

    /// Lists items with `list` and deletes each with `delete`, returning how many
    /// were found.
    ///
    /// The first failure aborts the sweep, leaving later items undeleted.
    fn delete_tagged<T>(
        &self,
        tag: &str,
        operations: &TaggedOperations<T, R>,
    ) -> Result<usize, JanitorError> {
        let items = (operations.list)(self, tag)?;
        for item in &items {
            if let Err(err) = (operations.delete)(self, item) {
                // List again so every item that deletion did not reach is named,
                // not only the one whose delete call failed.
                // Start from the whole listing: a failed re-list must not lose
                // the items after the failed deletion.
                let mut resource_ids: Vec<String> =
                    items.iter().map(operations.identifier).collect();
                resource_ids.extend(self.remaining_ids(tag, operations));
                resource_ids.sort();
                resource_ids.dedup();
                return Err(JanitorError::DeleteFailed {
                    resource_ids,
                    message: err.to_string(),
                });
            }
        }
        Ok(items.len())
    }

    /// Re-lists tagged servers and volumes and fails with `NotClean` if any
    /// remain.
    ///
    /// The message names up to five of each as `id@zone`.
    fn ensure_no_remaining(&self, tag: &str) -> Result<(), JanitorError> {
        const MAX_ITEMS_TO_SHOW: usize = 5;

        let remaining_servers = self.list_tagged_servers(tag)?;
        let remaining_volumes = self.list_tagged_volumes(tag)?;

        if remaining_servers.is_empty() && remaining_volumes.is_empty() {
            return Ok(());
        }

        let remaining_server_ids = remaining_servers
            .iter()
            .take(MAX_ITEMS_TO_SHOW)
            .map(|srv| format!("{}@{}", srv.id, srv.zone))
            .collect::<Vec<_>>()
            .join(", ");
        let remaining_volume_ids = remaining_volumes
            .iter()
            .take(MAX_ITEMS_TO_SHOW)
            .map(|vol| format!("{}@{}", vol.id, vol.zone))
            .collect::<Vec<_>>()
            .join(", ");

        let resource_ids = remaining_servers
            .iter()
            .map(|server| format!("{}@{}", server.id, server.zone))
            .chain(
                remaining_volumes
                    .iter()
                    .map(|volume| format!("{}@{}", volume.id, volume.zone)),
            )
            .collect();
        let message = format!(
            "servers remaining: {} [{}], volumes remaining: {} [{}] (showing up to {} of each)",
            remaining_servers.len(),
            remaining_server_ids,
            remaining_volumes.len(),
            remaining_volume_ids,
            MAX_ITEMS_TO_SHOW
        );
        Err(JanitorError::NotClean {
            resource_ids,
            message,
        })
    }

    /// Lists all servers in the project, keeping those carrying `tag`.
    fn list_tagged_servers(&self, tag: &str) -> Result<Vec<ScwServer>, JanitorError> {
        Ok(self
            .list_servers()?
            .into_iter()
            .filter(|srv| has_tag(&srv.tags, tag))
            .collect())
    }

    /// Lists all volumes in the project, keeping those carrying `tag`.
    fn list_tagged_volumes(&self, tag: &str) -> Result<Vec<ScwVolume>, JanitorError> {
        Ok(self
            .list_volumes()?
            .into_iter()
            .filter(|vol| has_tag(&vol.tags, tag))
            .filter(|vol| self.config.excluded_volume_id.as_deref() != Some(vol.id.as_str()))
            .collect())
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
