//! Tests for campaign errors and record sinks.

use super::{
    super::{
        campaign::{AttemptRecords, CampaignError, JsonLinesSink},
        record::{PhaseKind, PhaseRecord, PhaseStatus, RecordKind, SCHEMA_VERSION},
    },
    support::run_record,
};

#[test]
fn every_campaign_error_explains_what_happened() {
    let cases = vec![
        (
            CampaignError::NotEnabled {
                variable: "V",
                value: "1",
            },
            "disabled",
        ),
        (CampaignError::InvalidPlan(String::from("bad")), "invalid"),
        (
            CampaignError::CampaignAlreadyRunning {
                path: String::from("/tmp/l"),
            },
            "already running",
        ),
        (
            CampaignError::SweepFailed(String::from("boom")),
            "pre-sweep could not be completed",
        ),
        (
            CampaignError::SweepFoundResiduals(vec![String::from("srv-1")]),
            "found residual resources",
        ),
        (
            CampaignError::AttemptFailed(String::from("boom")),
            "attempt failed",
        ),
        (
            CampaignError::CleanupDoubt {
                residual_ids: vec![String::from("srv-1")],
                reason: String::from("listing failed"),
            },
            "cleanup could not be verified",
        ),
        (
            CampaignError::RecordWriteFailed {
                message: String::from("disk full"),
                residual: None,
            },
            "a record could not be written",
        ),
        (
            CampaignError::RecordWriteFailed {
                message: String::from("disk full"),
                residual: Some(String::from("srv-1")),
            },
            "the resources it names are srv-1",
        ),
    ];
    for (error, needle) in cases {
        assert!(error.to_string().contains(needle), "{error}");
    }
}

#[test]
fn attempt_records_are_written_run_first_then_phases() {
    let run = run_record(0);
    let phase = PhaseRecord {
        schema: SCHEMA_VERSION,
        kind: RecordKind::Phase,
        campaign_id: run.campaign_id.clone(),
        run_id: run.run_id.clone(),
        workload_id: run.workload_id.clone(),
        repetition: run.repetition,
        phase: PhaseKind::Sync,
        segment: 1,
        duration_nanos: 1,
        status: PhaseStatus::Ok,
    };
    let records = AttemptRecords {
        run,
        phases: vec![phase],
        resource_ids: Vec::new(),
    }
    .as_records();
    let [first, second] = records.as_slice() else {
        panic!("expected two records, got {}", records.len());
    };
    assert_eq!(first.kind(), RecordKind::Run);
    assert_eq!(second.kind(), RecordKind::Phase);
}

#[test]
fn a_json_lines_sink_returns_its_writer() {
    let sink = JsonLinesSink::new(Vec::<u8>::new());
    let mut buffer = sink.into_inner();
    assert_eq!(buffer.len(), 0);
    buffer.push(b'x');
    assert_eq!(buffer, vec![b'x']);
}

#[test]
fn two_runs_of_one_campaign_do_not_overlap() {
    use super::super::campaign::CampaignLock;

    let lock = CampaignLock::acquire("lock-test-campaign").expect("the first lock is free");
    let second = CampaignLock::acquire("lock-test-campaign");
    assert!(
        matches!(second, Err(CampaignError::CampaignAlreadyRunning { .. })),
        "a held campaign lock must refuse a second run"
    );
    drop(lock);
    CampaignLock::acquire("lock-test-campaign").expect("the lock is released with the guard");
}
