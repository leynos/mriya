//! Scaleway test-resource janitor.
//!
//! The janitor is designed for integration tests that provision real cloud
//! resources. It identifies resources belonging to a specific test run via a
//! unique tag (`mriya-test-run-<id>`) and deletes them, failing if anything
//! remains afterwards.

use thiserror::Error;

use crate::sync::{CommandRunner, ProcessCommandRunner, SyncError};

mod scw;
pub mod types;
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
        })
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
    /// Raised when resources remain after the sweep.
    #[error("resources remain after janitor sweep: {message}")]
    NotClean {
        /// Human-readable description of what remains.
        message: String,
    },
    /// Raised when command execution fails.
    #[error(transparent)]
    Runner(#[from] SyncError),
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
            .filter(|volume| volume.tags.iter().any(|candidate| candidate == &tag))
            .cloned()
            .collect::<Vec<_>>();
        Self::ensure_volumes_detached(&tagged_volumes)?;
        Self::ensure_no_tagged_server_attachments(&servers, &volumes)?;
        for server in &servers {
            self.delete_server(server)?;
        }
        for volume in &tagged_volumes {
            self.delete_volume(volume)?;
        }
        let deleted_servers = servers.len();
        let deleted_volumes = tagged_volumes.len();
        self.ensure_no_remaining(&tag)?;

        Ok(SweepSummary {
            deleted_servers,
            deleted_volumes,
        })
    }

    /// Fails unless no volume is attached to a tagged server.
    ///
    /// The check covers untagged volumes too: a tagged test server may use an
    /// existing configured cache that has no test-run tag. A missing
    /// attachment list is unknown, so the sweep refuses rather than deleting
    /// the server.
    fn ensure_no_tagged_server_attachments(
        servers: &[ScwServer],
        volumes: &[ScwVolume],
    ) -> Result<(), JanitorError> {
        let server_ids = servers
            .iter()
            .map(|server| server.id.as_str())
            .collect::<std::collections::BTreeSet<_>>();
        for volume in volumes {
            let Some(references) = &volume.references else {
                return Err(JanitorError::AttachmentUnknown {
                    volume_id: volume.id.clone(),
                });
            };
            let attached = references.iter().find_map(|reference| {
                reference
                    .product_resource_id
                    .as_deref()
                    .filter(|id| server_ids.contains(id))
            });
            if let Some(id) = attached {
                return Err(JanitorError::VolumeAttached {
                    volume_id: volume.id.clone(),
                    references: vec![id.to_owned()],
                });
            }
        }
        Ok(())
    }

    /// Fails unless every listed volume is known to be detached.
    ///
    /// The check runs before any server deletion: the CLI's server delete does
    /// not detach the cache first, so destroying the server could take the
    /// volume with it. A missing attachment list is unknown, not detached.
    fn ensure_volumes_detached(volumes: &[ScwVolume]) -> Result<(), JanitorError> {
        for volume in volumes {
            match &volume.references {
                Some(references) if references.is_empty() => {}
                Some(references) => {
                    let attached = references
                        .iter()
                        .filter_map(|reference| reference.product_resource_id.clone())
                        .collect();
                    return Err(JanitorError::VolumeAttached {
                        volume_id: volume.id.clone(),
                        references: attached,
                    });
                }
                None => {
                    return Err(JanitorError::AttachmentUnknown {
                        volume_id: volume.id.clone(),
                    });
                }
            }
        }
        Ok(())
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

        let message = format!(
            "servers remaining: {} [{}], volumes remaining: {} [{}] (showing up to {} of each)",
            remaining_servers.len(),
            remaining_server_ids,
            remaining_volumes.len(),
            remaining_volume_ids,
            MAX_ITEMS_TO_SHOW
        );
        Err(JanitorError::NotClean { message })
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

    /// Lists all volumes in the project, keeping those carrying `tag`.
    fn list_tagged_volumes(&self, tag: &str) -> Result<Vec<ScwVolume>, JanitorError> {
        Ok(self
            .list_volumes()?
            .into_iter()
            .filter(|vol| Self::has_tag(&vol.tags, tag))
            .collect())
    }
}

#[cfg(test)]
mod tests;
