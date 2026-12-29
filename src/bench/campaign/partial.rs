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
    /// The workspace whose pin is verified after the workload.
    pub(super) source: &'a camino::Utf8PathBuf,
    /// The rsync binary used to re-pin.
    pub(super) rsync_bin: &'a str,
    /// The pin taken before the workload.
    pub(super) tree: &'a crate::bench::record::TreePin,
}

/// Builds the partial-failure record from measurements already taken.
pub(super) fn record(
    inputs: PartialInputs<'_>,
    resource_ids: Vec<String>,
    allocation_uncertain: bool,
) -> PartialFailureRecord {
    PartialFailureRecord {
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
        resource_ids,
        allocation_uncertain,
        total_nanos: inputs.total_nanos,
        outcome: Some(inputs.outcome),
        phases: super::scaleway_facts::partial_phases(inputs.observations),
        reason: inputs.reason,
        cleanup_verified: false,
    }
}

/// Returns a failure carrying the partial record and any known identifiers.
pub(super) fn measured_failure(
    inputs: PartialInputs<'_>,
    resource_ids: Vec<String>,
    allocation_uncertain: bool,
) -> AttemptFailure {
    let reason = inputs.reason.clone();
    let partial = record(inputs, resource_ids.clone(), allocation_uncertain);
    AttemptFailure {
        reason,
        resource_ids,
        allocation_uncertain,
        partial: Some(Box::new(partial)),
    }
}

/// Re-pins the workspace and returns a failure with a partial record on error.
pub(super) fn verify_tree(
    inputs: PartialInputs<'_>,
    resource_ids: Vec<String>,
    allocation_uncertain: bool,
) -> Result<(), AttemptFailure> {
    let after = match super::tree_pin::tree_pin(inputs.source, inputs.rsync_bin) {
        Ok(after) => after,
        Err(err) => {
            let reason =
                format!("the working tree could not be re-pinned after the workload: {err}");
            return Err(measured_failure(
                PartialInputs { reason, ..inputs },
                resource_ids,
                true,
            ));
        }
    };
    if after != *inputs.tree {
        return Err(measured_failure(inputs, resource_ids, allocation_uncertain));
    }
    Ok(())
}

#[cfg(test)]
#[path = "partial_tests.rs"]
mod tests;
