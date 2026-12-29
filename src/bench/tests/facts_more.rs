//! Tests for the facts helpers that build partial records and redact URLs.

use std::time::Duration;

use super::super::{
    campaign::{RemoteUrl, measurement_summary, partial_phases, redact_remote},
    observe::RecordedObservation,
    record::{PhaseKind, PhaseStatus},
};

#[test]
fn an_http_remote_without_a_path_or_query_redacts_to_the_host() {
    assert_eq!(
        redact_remote(&RemoteUrl("https://user:token@github.com")),
        "https://github.com"
    );
    assert_eq!(
        redact_remote(&RemoteUrl("https://github.com")),
        "https://github.com"
    );
    assert_eq!(
        redact_remote(&RemoteUrl("https://github.com?token=secret")),
        "https://github.com"
    );
}

#[test]
fn partial_phases_number_repeated_observations_and_skip_starts() {
    let observations = vec![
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
    ];

    let phases = partial_phases(&observations);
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

#[test]
fn measurement_summary_counts_finished_observations_only() {
    let observations = vec![
        RecordedObservation::Started(PhaseKind::Allocate),
        RecordedObservation::Finished {
            phase: PhaseKind::Allocate,
            duration_nanos: 10,
            succeeded: true,
        },
        RecordedObservation::Unverified {
            phase: PhaseKind::CacheSave,
            duration_nanos: 20,
        },
    ];

    assert_eq!(
        measurement_summary(Duration::from_secs(2), &observations),
        "measured 2000000000 ns over 2 completed phase observations before the failure"
    );
    assert_eq!(
        measurement_summary(Duration::ZERO, &[]),
        "measured 0 ns over 0 completed phase observations before the failure"
    );
}
