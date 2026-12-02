//! Scaleway test-resource janitor.
//!
//! The janitor is designed for integration tests that provision real cloud
//! resources. It identifies resources belonging to a specific test run via a
//! unique tag (`mriya-test-run-<id>`) and deletes them, failing if anything
//! remains afterwards.

use thiserror::Error;

use crate::sync::{CommandOutput, CommandRunner, ProcessCommandRunner, SyncError};

mod scw;
pub mod types;
mod volume_steps;
pub use types::{ScwServer, ScwVolume};

/// Environment variable used by test harnesses to identify a test run.
pub const TEST_RUN_ID_ENV: &str = "MRIYA_TEST_RUN_ID";

/// Prefix used for test run tags applied to Scaleway resources.
pub const TEST_RUN_TAG_PREFIX: &str = "mriya-test-run-";

/// Default Scaleway CLI binary name.
pub const DEFAULT_SCW_BIN: &str = "scw";

/// Scaleway resource type for janitor operations.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
enum ResourceType {
    /// Instance servers.
    Servers,
    /// Block storage volumes.
    Volumes,
}

impl ResourceType {
    /// Returns the resource name used in scw CLI commands and JSON parsing.
    const fn as_str(self) -> &'static str {
        match self {
            Self::Servers => "servers",
            Self::Volumes => "volumes",
        }
    }
}

/// Configuration for a janitor sweep.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct JanitorConfig {
    /// Project id to scope resource discovery.
    pub project_id: String,
    /// Test run identifier used to build the tag.
    pub test_run_id: String,
    /// Path to the `scw` CLI binary.
    pub scw_bin: String,
    /// A retained volume the sweep must never delete, such as the cache volume
    /// the campaign reuses across attempts.
    pub excluded_volume_id: Option<String>,
}

impl JanitorConfig {
    /// Trims a required field and rejects blank values.
    ///
    /// # Errors
    ///
    /// Returns [`JanitorError::InvalidConfig`] when any required field is blank.
    fn require_non_blank(value: &str, field: &'static str) -> Result<String, JanitorError> {
        let trimmed = value.trim();
        if trimmed.is_empty() {
            return Err(JanitorError::InvalidConfig {
                field: field.to_owned(),
            });
        }
        Ok(trimmed.to_owned())
    }

    /// Constructs a config, trimming whitespace.
    ///
    /// # Errors
    ///
    /// Returns [`JanitorError::InvalidConfig`] when any required field is blank.
    pub fn new(
        project_id: impl Into<String>,
        test_run_id: impl Into<String>,
        scw_bin: impl Into<String>,
    ) -> Result<Self, JanitorError> {
        let raw_project_id = project_id.into();
        let raw_test_run_id = test_run_id.into();
        let raw_scw_bin = scw_bin.into();

        let trimmed_project_id = Self::require_non_blank(&raw_project_id, "project_id")?;
        let trimmed_test_run_id = Self::require_non_blank(&raw_test_run_id, "test_run_id")?;
        let trimmed_scw_bin = Self::require_non_blank(&raw_scw_bin, "scw_bin")?;
        Ok(Self {
            project_id: trimmed_project_id,
            test_run_id: trimmed_test_run_id,
            scw_bin: trimmed_scw_bin,
            excluded_volume_id: None,
        })
    }

    /// Protects `volume_id` from every sweep.
    #[must_use]
    pub fn with_excluded_volume(mut self, volume_id: impl Into<String>) -> Self {
        let trimmed = volume_id.into().trim().to_owned();
        self.excluded_volume_id = (!trimmed.is_empty()).then_some(trimmed);
        self
    }

    /// Returns the full tag used for this test run.
    #[must_use]
    pub fn test_run_tag(&self) -> String { format!("{TEST_RUN_TAG_PREFIX}{}", self.test_run_id) }
}

/// Summary of janitor work.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SweepSummary {
    /// Number of servers deleted during the sweep.
    pub deleted_servers: usize,
    /// Number of Block Storage volumes deleted during the sweep.
    pub deleted_volumes: usize,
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
    /// Raised when a tagged volume is still attached to another resource.
    #[error("volume {volume_id} is still attached to {references:?}; detach it before sweeping")]
    VolumeAttached {
        /// Volume that was not deleted.
        volume_id: String,
        /// Resources the provider reports as attached.
        references: Vec<String>,
    },
    /// Raised when the provider response omits a volume's attachment state.
    #[error(
        "volume {volume_id} has no attachment state in the provider response; refusing to sweep"
    )]
    AttachmentUnknown {
        /// Volume whose state is unknown.
        volume_id: String,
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
#[derive(Clone, Debug)]
pub struct Janitor<R: CommandRunner> {
    /// Project, test-run tag, and `scw` binary to use.
    config: JanitorConfig,
    /// Executes the `scw` commands; replaceable so tests can script outputs.
    runner: R,
}

impl Janitor<ProcessCommandRunner> {
    /// Creates a janitor wired to the real process runner.
    #[must_use]
    pub const fn with_process_runner(config: JanitorConfig) -> Self {
        Self::new(config, ProcessCommandRunner)
    }
}

impl<R: CommandRunner> Janitor<R> {
    /// Creates a new janitor using the provided configuration and runner.
    #[must_use]
    pub const fn new(config: JanitorConfig, runner: R) -> Self { Self { config, runner } }

    /// Performs a sweep and returns how many resources were deleted.
    ///
    /// The sweep checks every tagged volume's attachment state before deleting
    /// anything, so a cache on a tagged server is never destroyed with it. It
    /// then deletes tagged servers (waiting for deletion), deletes the
    /// now-detached volumes, and fails if any tagged resource remains.
    ///
    /// # Errors
    ///
    /// Returns [`JanitorError`] when `scw` fails, output cannot be parsed, or
    /// resources remain after deletion attempts.
    pub fn sweep(&self) -> Result<SweepSummary, JanitorError> {
        let tag = self.config.test_run_tag();

        let servers = self.list_tagged_servers(&tag)?;
        let volumes = self.list_volumes()?;
        let tagged_volumes = volumes
            .iter()
            .filter(|volume| Self::has_tag(&volume.tags, &tag))
            .filter(|volume| !self.is_excluded(volume))
            .cloned()
            .collect::<Vec<_>>();
        volume_steps::ensure_volumes_detached(&tagged_volumes)?;
        volume_steps::ensure_no_tagged_server_attachments(&servers, &volumes)?;

        let deleted_servers = self.delete_each(
            &tag,
            &servers,
            &TaggedOperations {
                list: Self::list_tagged_servers,
                delete: Self::delete_server,
                identifier: |server| format!("{}@{}", server.id, server.zone),
            },
        )?;
        let deleted_volumes = self.delete_each(
            &tag,
            &tagged_volumes,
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
        })
    }

    /// Returns every identifier a fresh listing still reports.
    fn remaining_ids<T>(&self, tag: &str, operations: &TaggedOperations<T, R>) -> Vec<String> {
        (operations.list)(self, tag).map_or_else(
            |_| Vec::new(),
            |items| items.iter().map(operations.identifier).collect(),
        )
    }

    /// Deletes every item in `items`, returning how many were listed.
    ///
    /// The first failure aborts the sweep, leaving later items undeleted.
    fn delete_each<T>(
        &self,
        tag: &str,
        items: &[T],
        operations: &TaggedOperations<T, R>,
    ) -> Result<usize, JanitorError> {
        for item in items {
            if let Err(err) = (operations.delete)(self, item) {
                // List again so every item that deletion did not reach is named,
                // not only the one whose delete call failed. Start from the
                // whole listing: a failed re-list must not lose the items after
                // the failed deletion.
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

    /// Reports whether `tags` contains `tag` exactly.
    fn has_tag(tags: &[String], tag: &str) -> bool { tags.iter().any(|existing| existing == tag) }

    /// Lists all servers in the project, keeping those carrying `tag`.
    fn list_tagged_servers(&self, tag: &str) -> Result<Vec<ScwServer>, JanitorError> {
        Ok(self
            .list_servers()?
            .into_iter()
            .filter(|srv| Self::has_tag(&srv.tags, tag))
            .collect())
    }

    /// Reports whether the configured retained volume protects `volume`.
    fn is_excluded(&self, volume: &ScwVolume) -> bool {
        self.config.excluded_volume_id.as_deref() == Some(volume.id.as_str())
    }

    /// Lists all volumes in the project, keeping those carrying `tag`.
    fn list_tagged_volumes(&self, tag: &str) -> Result<Vec<ScwVolume>, JanitorError> {
        Ok(self
            .list_volumes()?
            .into_iter()
            .filter(|vol| Self::has_tag(&vol.tags, tag))
            .filter(|vol| !self.is_excluded(vol))
            .collect())
    }
}

#[cfg(test)]
mod tests;
