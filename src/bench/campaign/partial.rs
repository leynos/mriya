//! Building a partial-failure record from an attempt that measured work.
//!
//! The record carries only facts the harness actually observed. A failure that
//! happens before a probe supplies the full pins cannot be written as a run
//! record, but its cost inputs must not disappear.

use super::{PlannedAttempt, ports::AttemptFailure};
use crate::bench::{
    observe::RecordedObservation,
    record::{PartialFailureRecord, ProviderProduct, RecordKind, RunOutcome, SCHEMA_VERSION},
};

/// The measurements and identities a partial-failure record needs.
pub(super) struct PartialInputs<'a> {
    /// Campaign the attempt belongs to.
    pub(super) campaign_id: &'a str,
    /// Identifier shared by the attempt's records.
    pub(super) run_id: &'a str,
    /// The planned attempt.
    pub(super) attempt: &'a PlannedAttempt,
    /// Provider zone.
    pub(super) location: &'a str,
    /// Measured lifetime.
    pub(super) total_nanos: u64,
    /// Workload outcome, when it ran.
    pub(super) outcome: RunOutcome,
    /// Phase observations.
    pub(super) observations: &'a [RecordedObservation],
    /// Why no complete record could be written.
    pub(super) reason: String,
}

/// Returns a failure carrying the partial record and any known identifiers.
pub(super) fn measured_failure(
    inputs: PartialInputs<'_>,
    resource_ids: Vec<String>,
    allocation_uncertain: bool,
) -> AttemptFailure {
    AttemptFailure {
        reason: inputs.reason.clone(),
        resource_ids,
        allocation_uncertain,
        partial: Some(Box::new(PartialFailureRecord {
            schema: SCHEMA_VERSION,
            kind: RecordKind::AttemptFailure,
            campaign_id: inputs.campaign_id.to_owned(),
            run_id: inputs.run_id.to_owned(),
            workload_id: inputs.attempt.workload_id.clone(),
            repetition: inputs.attempt.repetition,
            provider: ProviderProduct {
                provider: String::from("scaleway"),
                product: inputs.attempt.product.clone(),
                location: inputs.location.to_owned(),
            },
            total_nanos: inputs.total_nanos,
            outcome: Some(inputs.outcome),
            phases: super::scaleway_facts::partial_phases(inputs.observations),
            reason: inputs.reason,
            cleanup_verified: !allocation_uncertain,
        })),
    }
}
