//! The partial-failure record for an attempt whose probe could not be read.
//!
//! The workload and its teardown succeeded, so the measurements are real even
//! though the probe left the run's pins incomplete. This record preserves what
//! was measured, including the provider identifiers the attempt created, so a
//! reader is not asked to infer them from a run identifier.

use super::{PlannedAttempt, scaleway_facts::outcome_of};
use crate::{
    backend::InstanceRequest,
    bench::{
        observe::RecordedObservation,
        record::{
            PartialFailureRecord,
            PartialPhase,
            PhaseKind,
            PhaseStatus,
            ProviderProduct,
            RecordKind,
            SCHEMA_VERSION,
        },
    },
};

/// Inputs for the partial-failure record.
#[derive(Clone, Copy)]
pub(super) struct PartialContext<'a> {
    /// Campaign the attempt belongs to.
    pub(super) campaign_id: &'a str,
    /// Identifier shared by the attempt's records.
    pub(super) run_id: &'a str,
    /// The planned attempt.
    pub(super) attempt: &'a PlannedAttempt,
    /// The provider request.
    pub(super) request: &'a InstanceRequest,
    /// The measurements taken before the failure.
    pub(super) measured: &'a super::scaleway_measure::Measurement,
}

/// Builds the partial-failure record for an attempt whose probe could not be read.
pub(super) fn partial_failure(context: PartialContext<'_>) -> PartialFailureRecord {
    let PartialContext {
        campaign_id,
        run_id,
        attempt,
        request,
        measured,
    } = context;
    PartialFailureRecord {
        schema: SCHEMA_VERSION,
        kind: RecordKind::AttemptFailure,
        campaign_id: campaign_id.to_owned(),
        run_id: run_id.to_owned(),
        workload_id: attempt.workload_id.clone(),
        repetition: attempt.repetition,
        provider: ProviderProduct {
            provider: String::from("scaleway"),
            product: attempt.product.clone(),
            location: request.zone.clone(),
        },
        resource_ids: measured.resource_ids.clone(),
        // The instance is gone, but the tagged resource classes have not been
        // re-listed, so an unidentified resource may still exist.
        allocation_uncertain: true,
        total_nanos: measured.total_nanos,
        outcome: Some(outcome_of(&measured.output)),
        phases: numbered_phases(&measured.observations),
        reason: String::from("the pre-workload probe could not be read"),
        cleanup_verified: false,
    }
}

/// Numbers the finished observations by phase, skipping unstarted ones.
fn numbered_phases(observations: &[RecordedObservation]) -> Vec<PartialPhase> {
    let mut segments: std::collections::BTreeMap<PhaseKind, u32> =
        std::collections::BTreeMap::new();
    observations
        .iter()
        .filter_map(|observation| {
            let (phase, duration_nanos, status) = match observation {
                RecordedObservation::Started(_) => return None,
                RecordedObservation::Finished {
                    phase,
                    duration_nanos,
                    succeeded,
                } => (
                    *phase,
                    *duration_nanos,
                    if *succeeded {
                        PhaseStatus::Ok
                    } else {
                        PhaseStatus::Failed
                    },
                ),
                RecordedObservation::Unverified {
                    phase,
                    duration_nanos,
                } => (*phase, *duration_nanos, PhaseStatus::Unverified),
            };
            let segment = segments.entry(phase).or_insert(0);
            *segment = segment.saturating_add(1);
            Some(PartialPhase {
                phase,
                segment: *segment,
                duration_nanos,
                status,
            })
        })
        .collect()
}

#[cfg(test)]
#[path = "scaleway_probe_tests.rs"]
mod tests;
