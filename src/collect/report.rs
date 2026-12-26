//! Collection report model and retry policy.
//!
//! Kept apart from the driver so the serializable shape a manifest records is
//! reviewable on its own and the driver stays within the repository's
//! file-size budget.

use std::time::Duration;

use serde::{Deserialize, Serialize};

use super::verify::VerificationResult;

/// Default number of attempts for the digest step and for the transfer.
pub const DEFAULT_COLLECTION_ATTEMPTS: u32 = 3;

/// Default delay between collection attempts.
pub const DEFAULT_COLLECTION_RETRY_DELAY: Duration = Duration::from_secs(2);

/// Tuning for the collection driver.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct CollectionPolicy {
    /// Maximum attempts for the digest step and for the transfer.
    pub max_attempts: u32,
    /// Delay between failed attempts.
    pub retry_delay: Duration,
}

impl Default for CollectionPolicy {
    fn default() -> Self {
        Self {
            max_attempts: DEFAULT_COLLECTION_ATTEMPTS,
            retry_delay: DEFAULT_COLLECTION_RETRY_DELAY,
        }
    }
}

/// The collection outcome for one declared path.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum CollectStatus {
    /// The transfer completed and the checksum verification passed.
    Collected,
    /// The transfer failed after every attempt.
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
