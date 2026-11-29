//! Tests for the observation seam and its recorded form.

use std::time::Duration;

use super::super::{
    observe::{
        NoopObserver,
        Observation,
        RecordedObservation,
        RecordingObserver,
        RunObserver,
        time_phase,
    },
    record::PhaseKind,
};

#[test]
fn a_timed_phase_returns_the_work_and_records_a_success() {
    let observer = RecordingObserver::default();
    let value = time_phase(&observer, PhaseKind::Sync, || 7);
    assert_eq!(value, 7);
    assert_eq!(observer.phases(), vec![PhaseKind::Sync]);
    let finished = observer
        .observations()
        .into_iter()
        .find(|observation| observation.phase() == Some(PhaseKind::Sync))
        .expect("the finish is recorded");
    assert!(finished.succeeded());
    assert!(finished.duration_nanos().is_some());
}

#[test]
fn a_start_reports_no_phase_duration_or_success() {
    let start = RecordedObservation::Started(PhaseKind::Allocate);
    assert_eq!(start.phase(), None);
    assert_eq!(start.duration_nanos(), None);
    assert!(!start.succeeded());
}

#[test]
fn a_failed_finish_is_not_a_success() {
    let failed = RecordedObservation::Finished {
        phase: PhaseKind::Sync,
        duration_nanos: 1,
        succeeded: false,
    };
    assert_eq!(failed.phase(), Some(PhaseKind::Sync));
    assert_eq!(failed.duration_nanos(), Some(1));
    assert!(!failed.succeeded());
}

#[test]
fn an_unverified_finish_reports_its_phase_and_duration_but_not_success() {
    let unverified = RecordedObservation::Unverified {
        phase: PhaseKind::Teardown,
        duration_nanos: 5,
    };
    assert_eq!(unverified.phase(), Some(PhaseKind::Teardown));
    assert_eq!(unverified.duration_nanos(), Some(5));
    assert!(!unverified.succeeded());
}

#[test]
fn the_recorder_keeps_every_observation_in_arrival_order() {
    let observer = RecordingObserver::default();
    observer.observe(Observation::PhaseStarted(PhaseKind::Allocate));
    observer.observe(Observation::PhaseFinished {
        phase: PhaseKind::Allocate,
        duration: Duration::from_secs(1),
        succeeded: true,
    });
    observer.observe(Observation::PhaseStarted(PhaseKind::Sync));
    observer.observe(Observation::PhaseFinished {
        phase: PhaseKind::Sync,
        duration: Duration::from_millis(500),
        succeeded: false,
    });
    observer.observe(Observation::PhaseUnverified {
        phase: PhaseKind::Teardown,
        duration: Duration::from_secs(2),
        reason: "the listing failed",
    });

    let observations = observer.observations();
    assert_eq!(observations.len(), 5);
    assert_eq!(
        observations
            .iter()
            .map(RecordedObservation::duration_nanos)
            .collect::<Vec<_>>(),
        vec![
            None,
            Some(1_000_000_000),
            None,
            Some(500_000_000),
            Some(2_000_000_000)
        ]
    );
    assert_eq!(
        observer.phases(),
        vec![PhaseKind::Allocate, PhaseKind::Sync, PhaseKind::Teardown]
    );
}

#[test]
fn the_noop_observer_discards_every_observation() {
    let observer = NoopObserver;
    observer.observe(Observation::PhaseStarted(PhaseKind::Sync));
    observer.observe(Observation::PhaseFinished {
        phase: PhaseKind::Sync,
        duration: Duration::ZERO,
        succeeded: true,
    });
}
