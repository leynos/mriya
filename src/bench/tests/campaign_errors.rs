//! Tests for campaign errors and record sinks.

use rstest::rstest;

use super::{
    super::{
        campaign::{AttemptFailure, AttemptRecords, CampaignError, JsonLinesSink},
        record::{
            PartialFailureRecord,
            PartialPhase,
            PhaseKind,
            PhaseRecord,
            PhaseStatus,
            ProviderProduct,
            RecordKind,
            SCHEMA_VERSION,
        },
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
            CampaignError::TeardownNotReconcilable {
                reason: String::from("flexible IPs are not inventoried"),
            },
            "refused before allocation",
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

#[test]
fn a_driver_that_cannot_reconcile_its_resources_is_refused_before_any_work() {
    use super::{
        super::campaign::{CampaignError, TeardownCapability, run_campaign},
        campaign_doubles::{MemorySink, ScriptedDriver, plan},
    };

    let mut driver = ScriptedDriver::healthy(1);
    driver.capability = TeardownCapability::NotReconcilable {
        reason: String::from("flexible IPs are not inventoried"),
    };
    let mut sink = MemorySink::default();
    let error = run_campaign(&plan(1), Some("1"), &driver, &mut sink)
        .expect_err("the driver cannot prove its resources gone");
    assert!(
        matches!(error, CampaignError::TeardownNotReconcilable { .. }),
        "{error}"
    );
    assert_eq!(
        driver.calls(),
        Vec::<String>::new(),
        "no sweep or attempt may run"
    );
    assert!(sink.records.is_empty(), "no record may be written");
}

#[test]
fn a_partial_failure_is_written_before_the_campaign_stops() {
    use std::{collections::VecDeque, sync::Mutex};

    use super::{
        super::campaign::{CampaignError, run_campaign},
        campaign_doubles::{MemorySink, ScriptedDriver, plan},
    };

    let mut driver = ScriptedDriver::healthy(1);
    driver.runs = Mutex::new(VecDeque::from(vec![Err(failed_probe())]));
    let mut sink = MemorySink::default();
    let error =
        run_campaign(&plan(1), Some("1"), &driver, &mut sink).expect_err("the attempt failed");
    assert!(matches!(error, CampaignError::AttemptFailed(_)), "{error}");
    assert!(
        sink.records
            .iter()
            .any(|record| record.kind() == RecordKind::AttemptFailure),
        "the measurements must be persisted"
    );
}

#[rstest]
#[case(true)]
#[case(false)]
fn a_partial_record_write_failure_still_names_the_resources(#[case] fail_append: bool) {
    use std::{collections::VecDeque, sync::Mutex};

    use super::{
        super::campaign::{CampaignError, run_campaign},
        campaign_doubles::{PartialWriteSink, ScriptedDriver, plan},
    };

    let mut driver = ScriptedDriver::healthy(1);
    driver.runs = Mutex::new(VecDeque::from(vec![Err(failed_probe())]));
    let mut sink = PartialWriteSink {
        fail_append,
        ..PartialWriteSink::default()
    };
    let error =
        run_campaign(&plan(1), Some("1"), &driver, &mut sink).expect_err("the sink is full");
    let CampaignError::RecordWriteFailed {
        residual: Some(named),
        ..
    } = error
    else {
        panic!("expected a write failure naming the residual resources, got {error}");
    };
    assert!(named.contains("vol-1"), "{named}");
    assert!(named.contains("unlisted"), "{named}");
}

/// Returns the failure a probe that could not be read reports.
fn failed_probe() -> AttemptFailure {
    AttemptFailure {
        reason: String::from("the probe could not be read"),
        resource_ids: vec![String::from("vol-1")],
        allocation_uncertain: true,
        partial: Some(Box::new(partial_failure_record())),
    }
}

/// Returns the partial record such a failure persists.
fn partial_failure_record() -> PartialFailureRecord {
    PartialFailureRecord {
        schema: SCHEMA_VERSION,
        kind: RecordKind::AttemptFailure,
        campaign_id: String::from("c"),
        run_id: String::from("c/1"),
        workload_id: String::from("cold-build"),
        repetition: 1,
        provider: ProviderProduct {
            provider: String::from("scaleway"),
            product: String::from("DEV1-S"),
            location: String::from("fr-par-1"),
        },
        resource_ids: vec![String::from("vol-1")],
        allocation_uncertain: true,
        total_nanos: 1,
        outcome: None,
        phases: vec![PartialPhase {
            phase: PhaseKind::Sync,
            segment: 1,
            duration_nanos: 1,
            status: PhaseStatus::Ok,
        }],
        reason: String::from("the probe could not be read"),
        cleanup_verified: false,
    }
}
