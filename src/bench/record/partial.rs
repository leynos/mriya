//! A failed attempt that still has measurable cost inputs.
//!
//! A probe can fail after the workload ran and teardown succeeded. The full
//! [`RunRecord`](super::RunRecord) cannot be written without pins the probe
//! never supplied, so this record persists the available measurements and the
//! failure reason without inventing them.

use serde::{Deserialize, Serialize};

use super::{PhaseKind, PhaseStatus, ProviderProduct, RecordKind, RunOutcome};

/// One observed phase of a failed attempt.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PartialPhase {
    /// Which phase was observed.
    pub phase: PhaseKind,
    /// Which observation of that phase this is, counting from one.
    pub segment: u32,
    /// How long the phase took, in nanoseconds.
    pub duration_nanos: u64,
    /// Whether the phase reached its own success condition.
    pub status: PhaseStatus,
}

/// A failed attempt with the measurements that were available before failure.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PartialFailureRecord {
    /// Schema version this record was written with.
    pub schema: u32,
    /// Record kind tag.
    pub kind: RecordKind,
    /// Campaign the attempt belongs to.
    pub campaign_id: String,
    /// Identifier shared by the attempt's phase observations.
    pub run_id: String,
    /// Workload the attempt ran.
    pub workload_id: String,
    /// Which repetition of the workload this was.
    pub repetition: u32,
    /// Provider, product and location the attempt targeted.
    pub provider: ProviderProduct,
    /// Measured attempt lifetime, in nanoseconds.
    pub total_nanos: u64,
    /// The workload outcome, when the workload ran.
    pub outcome: Option<RunOutcome>,
    /// Phase observations captured before the failure.
    pub phases: Vec<PartialPhase>,
    /// Why the attempt could not produce a complete record.
    pub reason: String,
    /// Whether teardown was verified before the failure was recorded.
    pub cleanup_verified: bool,
}
