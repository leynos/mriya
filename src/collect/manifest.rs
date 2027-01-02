//! The run manifest and its atomic writer.
//!
//! `mriya run --collect-to` records what ran and what was collected in
//! `mriya-manifest.json` inside the collection destination. The model follows
//! the benchmark records in [`crate::bench::record`]: closed `serde` structs,
//! integer quantities, an explicit schema version, and a kebab-case outcome
//! vocabulary. The writer creates a temporary file in the destination
//! directory and renames it into place, so a reader never sees a half-written
//! manifest.

use std::{
    collections::BTreeMap,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use camino::{Utf8Path, Utf8PathBuf};
use cap_std::{ambient_authority, fs_utf8::Dir};
use serde::{Deserialize, Serialize};
use thiserror::Error;
use uuid::Uuid;

use super::{CollectionReport, MANIFEST_FILE_NAME};
use crate::bench::{
    observe::RecordedObservation,
    record::{PhaseKind, PhaseStatus},
};

/// Schema version written into every manifest.
pub const MANIFEST_SCHEMA_VERSION: u32 = 1;

/// The `mriya` version that produced the manifest.
pub const MRIYA_VERSION: &str = env!("CARGO_PKG_VERSION");

/// Errors raised while serializing or writing the manifest.
#[derive(Debug, Error)]
pub enum ManifestError {
    /// The manifest could not be serialized as JSON.
    #[error("failed to serialize the run manifest: {0}")]
    Serialize(#[from] serde_json::Error),
    /// The temporary file or the final rename failed.
    #[error("failed to write the run manifest in `{directory}`: {message}")]
    Write {
        /// Destination directory the manifest targets.
        directory: Utf8PathBuf,
        /// Why the write or rename failed.
        message: String,
    },
}

/// How the run ended.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum ManifestOutcome {
    /// The workload ran and teardown succeeded; `exit_status` holds its status.
    Completed,
    /// A phase, teardown, or exit-status check failed; `error` says why.
    Error,
}

/// The teardown outcome derived from the recorded observations.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum TeardownOutcome {
    /// Teardown confirmed the instance is gone.
    Succeeded,
    /// Teardown ran but failed.
    Failed,
    /// Teardown finished but its success could not be confirmed.
    Unverified,
    /// No teardown ran because provisioning never created an instance.
    NotRun,
}

/// One observed phase, recorded with its segment number.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct PhaseTiming {
    /// Which phase was observed.
    pub phase: PhaseKind,
    /// Which observation of that phase this is, counting from one.
    pub segment: u32,
    /// How long the phase took, in nanoseconds.
    pub duration_nanos: u64,
    /// Whether the phase reached its own success condition.
    pub status: PhaseStatus,
}

/// The JSON manifest written to `mriya-manifest.json`.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct RunManifest {
    /// Schema version this manifest was written with.
    pub schema_version: u32,
    /// The `mriya` version that produced the run.
    pub mriya_version: String,
    /// The workload argument vector before any timeout wrapper.
    pub command: Vec<String>,
    /// The command line sent over SSH, including any timeout wrapper.
    pub rendered_command: String,
    /// The workload timeout in seconds, when one was set.
    pub timeout_seconds: Option<u64>,
    /// Wall-clock start time as Unix epoch milliseconds.
    pub started_at_unix_ms: u64,
    /// Wall-clock end time as Unix epoch milliseconds.
    pub ended_at_unix_ms: u64,
    /// Phase durations in observation order.
    pub phases: Vec<PhaseTiming>,
    /// Whether the run completed or errored.
    pub outcome: ManifestOutcome,
    /// The workload exit status, when one was observed.
    pub exit_status: Option<i32>,
    /// Whether `exit_status` is 124 or 137 and a timeout was configured.
    pub timed_out: bool,
    /// The error text reported for the run, when it failed.
    pub error: Option<String>,
    /// The teardown result.
    pub teardown: TeardownOutcome,
    /// The collection report, when collection ran.
    pub collection: Option<CollectionReport>,
}

/// Records the observer's phase observations as manifest timings.
///
/// # Parameters
/// - `observations`: every observation the recording observer received.
///
/// # Returns
/// One timing per finished or unverified phase, in arrival order, numbered per
/// phase from one.
///
/// # Examples
///
/// ```
/// use mriya::{
///     bench::{
///         observe::RecordedObservation,
///         record::{PhaseKind, PhaseStatus},
///     },
///     collect::phase_timings,
/// };
///
/// let timings = phase_timings(&[RecordedObservation::Finished {
///     phase: PhaseKind::Sync,
///     duration_nanos: 5,
///     succeeded: true,
/// }]);
/// assert_eq!(timings.len(), 1);
/// assert_eq!(
///     timings.first().map(|timing| timing.status),
///     Some(PhaseStatus::Ok)
/// );
/// ```
#[must_use]
pub fn phase_timings(observations: &[RecordedObservation]) -> Vec<PhaseTiming> {
    let mut segments: BTreeMap<PhaseKind, u32> = BTreeMap::new();
    let mut timings = Vec::new();
    for observation in observations {
        let Some((phase, duration_nanos, status)) = timing_from(observation) else {
            continue;
        };
        let segment = segments.entry(phase).or_insert(0);
        *segment = segment.saturating_add(1);
        timings.push(PhaseTiming {
            phase,
            segment: *segment,
            duration_nanos,
            status,
        });
    }
    timings
}

/// Converts one observation into its phase, duration and status.
const fn timing_from(observation: &RecordedObservation) -> Option<(PhaseKind, u64, PhaseStatus)> {
    match observation {
        RecordedObservation::Started(_) => None,
        RecordedObservation::Finished {
            phase,
            duration_nanos,
            succeeded,
        } => Some((
            *phase,
            *duration_nanos,
            if *succeeded {
                PhaseStatus::Ok
            } else {
                PhaseStatus::Failed
            },
        )),
        RecordedObservation::Unverified {
            phase,
            duration_nanos,
        } => Some((*phase, *duration_nanos, PhaseStatus::Unverified)),
    }
}

/// Derives the teardown outcome from the recorded observations.
///
/// # Parameters
/// - `observations`: every observation the recording observer received.
///
/// # Returns
/// The last teardown outcome seen, or [`TeardownOutcome::NotRun`] when no
/// teardown phase was recorded.
#[must_use]
pub fn teardown_outcome(observations: &[RecordedObservation]) -> TeardownOutcome {
    observations
        .iter()
        .rev()
        .find_map(teardown_from)
        .unwrap_or(TeardownOutcome::NotRun)
}

/// Maps one observation to its teardown outcome, or `None` when it concerns
/// another phase.
const fn teardown_from(observation: &RecordedObservation) -> Option<TeardownOutcome> {
    match observation {
        RecordedObservation::Finished {
            phase: PhaseKind::Teardown,
            succeeded,
            ..
        } => Some(if *succeeded {
            TeardownOutcome::Succeeded
        } else {
            TeardownOutcome::Failed
        }),
        RecordedObservation::Unverified {
            phase: PhaseKind::Teardown,
            ..
        } => Some(TeardownOutcome::Unverified),
        _ => None,
    }
}

/// Reports whether an exit status is the timeout hint.
///
/// # Parameters
/// - `timeout_seconds`: the configured timeout, when one was set.
/// - `exit_status`: the workload's exit status, when one was observed.
///
/// # Returns
/// `true` when a timeout was configured and the status is 124 (the `timeout`
/// utility's own status) or 137 (killed after `--kill-after`). A 137 can also
/// come from `SIGKILL` for another reason, so this is a hint rather than proof.
#[must_use]
pub const fn is_timed_out(timeout_seconds: Option<u64>, exit_status: Option<i32>) -> bool {
    timeout_seconds.is_some() && matches!(exit_status, Some(124 | 137))
}

/// Converts `time` to Unix epoch milliseconds.
///
/// # Parameters
/// - `time`: the wall-clock instant to convert.
///
/// # Returns
/// Milliseconds since the Unix epoch, saturating at zero before the epoch and
/// at `u64::MAX` afterwards.
#[must_use]
pub fn unix_millis(time: SystemTime) -> u64 {
    let duration = time.duration_since(UNIX_EPOCH).unwrap_or(Duration::ZERO);
    u64::try_from(duration.as_millis()).unwrap_or(u64::MAX)
}

/// Serializes `manifest` and writes it atomically to
/// `<destination>/mriya-manifest.json`.
///
/// The content is written to a uniquely named temporary file in the same
/// directory and then renamed over the destination name, so a reader sees
/// either the old manifest or the complete new one.
///
/// # Parameters
/// - `destination`: the prepared collection destination directory.
/// - `manifest`: the manifest to write.
///
/// # Returns
/// The path of the written manifest.
///
/// # Errors
///
/// Returns [`ManifestError::Serialize`] when the manifest cannot be encoded as
/// JSON, or [`ManifestError::Write`] when the directory cannot be opened, the
/// temporary file cannot be written, or the rename fails.
pub fn write_manifest(
    destination: &Utf8Path,
    manifest: &RunManifest,
) -> Result<Utf8PathBuf, ManifestError> {
    let mut bytes = serde_json::to_vec_pretty(manifest)?;
    bytes.push(b'\n');
    let directory = Dir::open_ambient_dir(destination, ambient_authority())
        .map_err(|error| write_error(destination, &error))?;
    let suffix = Uuid::new_v4().simple();
    let temporary = format!(".{MANIFEST_FILE_NAME}.{suffix}.tmp");
    directory
        .write(&temporary, &bytes)
        .map_err(|error| write_error(destination, &error))?;
    if let Err(error) = directory.rename(&temporary, &directory, MANIFEST_FILE_NAME) {
        // A failed rename must not leave the temporary file behind. The
        // cleanup outcome is discarded on purpose: the rename error is the
        // one the caller needs to see.
        let _cleanup = directory.remove_file(&temporary);
        return Err(write_error(destination, &error));
    }
    Ok(destination.join(MANIFEST_FILE_NAME))
}

/// Builds a write error for `destination`.
fn write_error(destination: &Utf8Path, error: &std::io::Error) -> ManifestError {
    ManifestError::Write {
        directory: destination.to_path_buf(),
        message: error.to_string(),
    }
}

#[cfg(test)]
#[path = "manifest_tests.rs"]
mod tests;
