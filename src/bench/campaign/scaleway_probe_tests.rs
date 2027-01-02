//! Tests for the partial-failure record written when a probe is unreadable.

use super::{PartialContext, partial_failure};
use crate::{
    backend::InstanceRequest,
    bench::{
        campaign::{PlannedAttempt, scaleway_measure::Measurement},
        observe::RecordedObservation,
        record::{
            PhaseKind,
            PhaseStatus,
            ProviderProduct,
            RecordKind,
            RunOutcome,
            SCHEMA_VERSION,
            TreePin,
        },
    },
    sync::RemoteCommandOutput,
};

/// Builds a planned attempt with one repetition for the record.
fn attempt() -> PlannedAttempt {
    PlannedAttempt {
        workload_id: String::from("cold-build"),
        repetition: 2,
        role: crate::bench::record::RunRole::Timed,
        provider: String::from("scaleway"),
        product: String::from("DEV1-S"),
        planned_lifetime_nanos: 60_000_000_000,
        estimated_micros: 10,
    }
}

/// Builds a minimal request for the partial record's location.
fn request() -> InstanceRequest {
    InstanceRequest {
        image_label: String::from("ubuntu"),
        instance_type: String::from("DEV1-S"),
        zone: String::from("fr-par-1"),
        project_id: String::from("proj"),
        organisation_id: None,
        architecture: String::from("x86_64"),
        volume_id: None,
        boot_volume: crate::boot_volume::BootVolumeRequest::default(),
        cloud_init_user_data: None,
    }
}

/// Builds a measurement with mixed observations for numbering checks.
fn measurement() -> Measurement {
    Measurement {
        tree: TreePin {
            remote: String::from("git@github.com:leynos/mriya.git"),
            commit: String::from("abc"),
            tree_digest: String::from("def"),
            dirty: false,
            size_bytes: 1,
            file_count: 1,
        },
        command: vec![String::from("true")],
        total_nanos: 123,
        probe_stdout: String::from("unreadable"),
        output: RemoteCommandOutput {
            exit_code: Some(7),
            stdout: String::from("out"),
            stderr: String::from("err"),
        },
        observations: vec![
            RecordedObservation::Started(PhaseKind::Allocate),
            RecordedObservation::Finished {
                phase: PhaseKind::Allocate,
                duration_nanos: 10,
                succeeded: true,
            },
            RecordedObservation::Finished {
                phase: PhaseKind::Allocate,
                duration_nanos: 20,
                succeeded: false,
            },
            RecordedObservation::Unverified {
                phase: PhaseKind::CacheSave,
                duration_nanos: 30,
            },
            RecordedObservation::Started(PhaseKind::Sync),
            RecordedObservation::Finished {
                phase: PhaseKind::Sync,
                duration_nanos: 40,
                succeeded: true,
            },
            RecordedObservation::Unverified {
                phase: PhaseKind::Sync,
                duration_nanos: 50,
            },
        ],
        resource_ids: vec![String::from("srv-1")],
    }
}

#[test]
fn a_partial_failure_records_measurements_and_numbered_phases() {
    let attempt = attempt();
    let request = request();
    let measured = measurement();
    let record = partial_failure(PartialContext {
        campaign_id: "campaign",
        run_id: "campaign/scaleway/DEV1-S/cold-build/2",
        attempt: &attempt,
        request: &request,
        measured: &measured,
    });

    assert_eq!(record.schema, SCHEMA_VERSION);
    assert_eq!(record.kind, RecordKind::AttemptFailure);
    assert_eq!(record.campaign_id, "campaign");
    assert_eq!(record.run_id, "campaign/scaleway/DEV1-S/cold-build/2");
    assert_eq!(record.workload_id, "cold-build");
    assert_eq!(record.repetition, 2);
    assert_eq!(
        record.provider,
        ProviderProduct {
            provider: String::from("scaleway"),
            product: String::from("DEV1-S"),
            location: String::from("fr-par-1"),
        }
    );
    assert_eq!(record.resource_ids, vec![String::from("srv-1")]);
    assert!(record.allocation_uncertain);
    assert_eq!(record.total_nanos, 123);
    assert_eq!(
        record.outcome,
        Some(RunOutcome::Failed {
            exit_code: 7,
            summary: String::from("the workload exited non-zero"),
        })
    );
    assert_eq!(record.reason, "the pre-workload probe could not be read");
    assert!(!record.cleanup_verified);

    let phases = record.phases;
    let summary = phases
        .iter()
        .map(|phase| {
            (
                phase.phase,
                phase.segment,
                phase.duration_nanos,
                phase.status,
            )
        })
        .collect::<Vec<_>>();
    assert_eq!(
        summary,
        vec![
            (PhaseKind::Allocate, 1, 10, PhaseStatus::Ok),
            (PhaseKind::Allocate, 2, 20, PhaseStatus::Failed),
            (PhaseKind::CacheSave, 1, 30, PhaseStatus::Unverified),
            (PhaseKind::Sync, 1, 40, PhaseStatus::Ok),
            (PhaseKind::Sync, 2, 50, PhaseStatus::Unverified),
        ]
    );
}
