//! Collection report model, retry policy and stderr summary.
//!
//! Kept apart from the driver so the serializable shape a manifest records is
//! reviewable on its own and the driver stays within the repository's
//! file-size budget. The summary renderer turns the same report into the
//! one-line-per-path text the CLI prints.

use std::time::Duration;

use serde::{Deserialize, Serialize};

use super::verify::{FileEntry, VerificationResult, VerificationStatus};

/// Default number of attempts for the digest step and for the transfer.
pub const DEFAULT_COLLECTION_ATTEMPTS: u32 = 3;

/// Default delay between collection attempts.
pub const DEFAULT_COLLECTION_RETRY_DELAY: Duration = Duration::from_secs(2);

/// Default maximum time one guest digest command may run.
///
/// The digest is bounded locally so a `sha256sum` blocked on a guest
/// filesystem cannot hold teardown open while `sshd` still responds to
/// keepalives. Thirty minutes leaves room for healthy hashes of large
/// artefacts. Library callers can override [`CollectionPolicy::digest_timeout`]
/// and `mriya run` exposes `--collect-digest-timeout` for the same purpose.
pub const DEFAULT_COLLECTION_DIGEST_TIMEOUT: Duration = Duration::from_mins(30);

/// Tuning for the collection driver.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct CollectionPolicy {
    /// Maximum attempts for the digest step and for the transfer.
    pub max_attempts: u32,
    /// Delay between failed attempts.
    pub retry_delay: Duration,
    /// Maximum time one guest digest command may run before it is stopped.
    pub digest_timeout: Duration,
}

impl Default for CollectionPolicy {
    fn default() -> Self {
        Self {
            max_attempts: DEFAULT_COLLECTION_ATTEMPTS,
            retry_delay: DEFAULT_COLLECTION_RETRY_DELAY,
            digest_timeout: DEFAULT_COLLECTION_DIGEST_TIMEOUT,
        }
    }
}

/// The collection outcome for one declared path.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum CollectStatus {
    /// The transfer completed and the checksum verification passed.
    Collected,
    /// The transfer failed after every attempt, or the path was rejected by
    /// the workspace boundary check before transfer.
    Failed,
    /// The transfer completed but integrity could not be confirmed: the guest
    /// digest was unavailable or the received files did not match it.
    Unverified,
}

/// The outcome recorded for one declared path.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct PathReport {
    /// The normalized declared path.
    pub path: String,
    /// What happened to this path.
    pub status: CollectStatus,
    /// Number of transfer attempts made.
    pub attempts: u32,
    /// The last error text, when the path failed or could not be verified.
    pub last_error: Option<String>,
    /// Verification detail, when a transfer completed.
    pub verification: Option<VerificationResult>,
    /// Time spent on this path, in nanoseconds.
    pub duration_nanos: u64,
}

/// The outcome of collecting every declared path.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct CollectionReport {
    /// Per-path outcomes in declaration order.
    pub paths: Vec<PathReport>,
    /// Total collection time, in nanoseconds.
    pub total_duration_nanos: u64,
}

/// The phrase used when no verification result was recorded.
const VERIFICATION_NOT_CHECKED: &str = "not verified";

/// Formats a one-line-per-path summary of `report` for stderr.
///
/// Each path line names the path, its status, its attempts, its verification
/// status, the number of received files and the last error; the final line
/// gives the total collection time. An empty report renders the empty string,
/// so a manifest-only run prints nothing.
///
/// # Parameters
/// - `report`: the collection report to summarize.
///
/// # Returns
/// The summary lines joined by newlines, or the empty string when no paths
/// were declared.
///
/// # Examples
///
/// ```
/// use mriya::collect::{CollectionReport, render_collection_summary};
///
/// let report = CollectionReport {
///     paths: Vec::new(),
///     total_duration_nanos: 5,
/// };
/// assert_eq!(render_collection_summary(&report), "");
/// ```
#[must_use]
pub fn render_collection_summary(report: &CollectionReport) -> String {
    if report.paths.is_empty() {
        return String::new();
    }
    let total = report.total_duration_nanos;
    let mut lines: Vec<String> = report.paths.iter().map(render_path_line).collect();
    lines.push(format!("collection: total time {total} ns"));
    lines.join("\n")
}

/// Formats the summary line for one collected path.
fn render_path_line(entry: &PathReport) -> String {
    let name = &entry.path;
    let status = status_word(entry.status);
    let attempts = entry.attempts;
    let verification = entry
        .verification
        .as_ref()
        .map_or(VERIFICATION_NOT_CHECKED, verification_phrase);
    let files = entry
        .verification
        .as_ref()
        .map_or(0, |result| result.files.len());
    let reason = entry
        .last_error
        .as_deref()
        .map_or_else(String::new, |detail| format!(" ({detail})"));
    format!(
        concat!(
            "collection: {name}: {status} after {attempts} attempt(s), ",
            "{verification}, {files} file(s){reason}"
        ),
        name = name,
        status = status,
        attempts = attempts,
        verification = verification,
        files = files,
        reason = reason
    )
}

/// Returns the report word for `status`.
///
/// # Parameters
/// - `status`: the collection outcome to name.
///
/// # Returns
/// The lowercase word for `status`.
const fn status_word(status: CollectStatus) -> &'static str {
    match status {
        CollectStatus::Collected => "collected",
        CollectStatus::Failed => "failed",
        CollectStatus::Unverified => "unverified",
    }
}

/// Returns the summary phrase for `result`.
///
/// # Parameters
/// - `result`: the verification result recorded for a path.
///
/// # Returns
/// The phrase describing `result.status`, such as `verification verified`.
const fn verification_phrase(result: &VerificationResult) -> &'static str {
    match result.status {
        VerificationStatus::Verified => "verification verified",
        VerificationStatus::Unavailable => "verification unavailable",
        VerificationStatus::Mismatch => "verification mismatch",
    }
}

/// Returns the total number of received files recorded in `report`.
///
/// # Parameters
/// - `report`: the collection report to inspect.
///
/// # Returns
/// The sum of the recorded file entries across all paths.
#[must_use]
pub fn collected_file_count(report: &CollectionReport) -> usize {
    report
        .paths
        .iter()
        .filter_map(|path| path.verification.as_ref())
        .map(|verification| verification.files.len())
        .sum()
}

/// Returns every received file entry recorded in `report`.
///
/// # Parameters
/// - `report`: the collection report to inspect.
///
/// # Returns
/// Borrowed entries for every recorded file, in path and listing order.
#[must_use]
pub fn collected_files(report: &CollectionReport) -> Vec<&FileEntry> {
    report
        .paths
        .iter()
        .filter_map(|path| path.verification.as_ref())
        .flat_map(|verification| verification.files.iter())
        .collect()
}

#[cfg(test)]
#[path = "report_tests.rs"]
mod tests;
