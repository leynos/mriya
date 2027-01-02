//! Unit tests for the run manifest model, helpers and atomic writer.

use std::time::{Duration, UNIX_EPOCH};

use camino::Utf8PathBuf;
use cap_std::{ambient_authority, fs_utf8::Dir};
use rstest::rstest;
use tempfile::TempDir;

use super::{
    MANIFEST_SCHEMA_VERSION,
    MRIYA_VERSION,
    ManifestError,
    ManifestOutcome,
    PhaseTiming,
    RunManifest,
    TeardownOutcome,
    is_timed_out,
    phase_timings,
    teardown_outcome,
    unix_millis,
    write_manifest,
};
use crate::{
    bench::{
        observe::RecordedObservation,
        record::{PhaseKind, PhaseStatus},
    },
    collect::CollectionReport,
};

/// Builds a sample manifest with one phase and an empty collection report.
fn sample_manifest() -> RunManifest {
    RunManifest {
        schema_version: MANIFEST_SCHEMA_VERSION,
        mriya_version: String::from(MRIYA_VERSION),
        command: vec![String::from("cargo"), String::from("test")],
        rendered_command: String::from("timeout --kill-after=30s 30s cargo test"),
        timeout_seconds: Some(30),
        started_at_unix_ms: 1_000,
        ended_at_unix_ms: 2_000,
        phases: vec![PhaseTiming {
            phase: PhaseKind::RemoteExecution,
            segment: 1,
            duration_nanos: 500,
            status: PhaseStatus::Ok,
        }],
        outcome: ManifestOutcome::Completed,
        exit_status: Some(0),
        timed_out: false,
        error: None,
        teardown: TeardownOutcome::Succeeded,
        collection: Some(CollectionReport {
            paths: Vec::new(),
            total_duration_nanos: 1,
        }),
    }
}

/// Creates a temporary UTF-8 destination directory.
fn temp_destination() -> (TempDir, Utf8PathBuf) {
    let temp = TempDir::new().expect("temp dir");
    let destination = Utf8PathBuf::from_path_buf(temp.path().to_path_buf()).expect("UTF-8 path");
    (temp, destination)
}

#[test]
fn a_manifest_round_trips_through_json_with_kebab_case_vocabularies() {
    let manifest = sample_manifest();

    let json = serde_json::to_string(&manifest).expect("manifest serializes");
    let parsed: RunManifest = serde_json::from_str(&json).expect("manifest parses");

    assert_eq!(parsed, manifest);
    assert!(json.contains(r#""outcome":"completed""#), "{json}");
    assert!(json.contains(r#""teardown":"succeeded""#), "{json}");
}

#[test]
fn unknown_manifest_fields_are_rejected() {
    let mut value = serde_json::to_value(sample_manifest()).expect("value serializes");
    let serde_json::Value::Object(map) = &mut value else {
        panic!("a manifest serializes to an object");
    };
    map.insert(String::from("unexpected"), serde_json::json!(true));

    let error = serde_json::from_value::<RunManifest>(value).expect_err("unknown field rejected");

    assert!(error.to_string().contains("unknown field"), "{error}");
}

#[rstest]
#[case::no_timeout_124(Some(124), None, false)]
#[case::timeout_124(Some(124), Some(60), true)]
#[case::timeout_137(Some(137), Some(60), true)]
#[case::timeout_normal_exit(Some(0), Some(60), false)]
#[case::timeout_missing_status(None, Some(60), false)]
#[case::no_timeout_normal_exit(Some(0), None, false)]
fn timeout_hint_requires_a_configured_timeout(
    #[case] exit_status: Option<i32>,
    #[case] timeout_seconds: Option<u64>,
    #[case] expected: bool,
) {
    assert_eq!(is_timed_out(timeout_seconds, exit_status), expected);
}

#[test]
fn phase_timings_number_repeated_segments_from_one() {
    let observations = vec![
        RecordedObservation::Started(PhaseKind::Bootstrap),
        RecordedObservation::Finished {
            phase: PhaseKind::Bootstrap,
            duration_nanos: 10,
            succeeded: true,
        },
        RecordedObservation::Finished {
            phase: PhaseKind::Sync,
            duration_nanos: 20,
            succeeded: false,
        },
        RecordedObservation::Finished {
            phase: PhaseKind::Bootstrap,
            duration_nanos: 30,
            succeeded: true,
        },
        RecordedObservation::Unverified {
            phase: PhaseKind::Teardown,
            duration_nanos: 40,
        },
    ];

    let timings = phase_timings(&observations);

    assert_eq!(timings.len(), 4);
    assert_eq!(timings.first().expect("first").segment, 1);
    assert_eq!(timings.get(1).expect("second").status, PhaseStatus::Failed);
    assert_eq!(timings.get(2).expect("third").phase, PhaseKind::Bootstrap);
    assert_eq!(timings.get(2).expect("third").segment, 2);
    assert_eq!(
        timings.get(3).expect("fourth").status,
        PhaseStatus::Unverified
    );
}

#[rstest]
#[case::no_observations(Vec::new(), TeardownOutcome::NotRun)]
#[case::succeeded(
    vec![RecordedObservation::Finished {
        phase: PhaseKind::Teardown,
        duration_nanos: 1,
        succeeded: true,
    }],
    TeardownOutcome::Succeeded
)]
#[case::failed(
    vec![RecordedObservation::Finished {
        phase: PhaseKind::Teardown,
        duration_nanos: 1,
        succeeded: false,
    }],
    TeardownOutcome::Failed
)]
#[case::unverified(
    vec![RecordedObservation::Unverified {
        phase: PhaseKind::Teardown,
        duration_nanos: 1,
    }],
    TeardownOutcome::Unverified
)]
fn teardown_outcome_reads_the_teardown_observation(
    #[case] observations: Vec<RecordedObservation>,
    #[case] expected: TeardownOutcome,
) {
    assert_eq!(teardown_outcome(&observations), expected);
}

#[test]
fn unix_millis_converts_epoch_time() {
    assert_eq!(unix_millis(UNIX_EPOCH), 0);
    assert_eq!(
        unix_millis(UNIX_EPOCH + Duration::from_millis(1_500)),
        1_500
    );
    assert_eq!(
        unix_millis(UNIX_EPOCH - Duration::from_secs(1)),
        0,
        "a time before the epoch saturates at zero"
    );
}

#[test]
fn the_manifest_is_written_atomically_without_leftover_temp_files() {
    let (_temp, destination) = temp_destination();
    let manifest = sample_manifest();

    let written = write_manifest(&destination, &manifest).expect("manifest writes");

    assert_eq!(written, destination.join("mriya-manifest.json"));
    let dir = Dir::open_ambient_dir(&destination, ambient_authority()).expect("destination opens");
    let names: Vec<String> = dir
        .entries()
        .expect("entries read")
        .map(|entry| {
            entry
                .expect("entry reads")
                .file_name()
                .expect("name is UTF-8")
        })
        .collect();
    assert_eq!(names, vec![String::from("mriya-manifest.json")]);
    let content = dir
        .read_to_string("mriya-manifest.json")
        .expect("manifest reads");
    let parsed: RunManifest = serde_json::from_str(&content).expect("manifest parses");
    assert_eq!(parsed, manifest);
}

#[test]
fn writing_the_manifest_replaces_an_existing_one() {
    let (_temp, destination) = temp_destination();
    let mut first = sample_manifest();
    first.exit_status = Some(1);
    write_manifest(&destination, &first).expect("first write");
    let mut second = sample_manifest();
    second.exit_status = Some(0);

    write_manifest(&destination, &second).expect("second write");

    let dir = Dir::open_ambient_dir(&destination, ambient_authority()).expect("destination opens");
    let content = dir
        .read_to_string("mriya-manifest.json")
        .expect("manifest reads");
    let parsed: RunManifest = serde_json::from_str(&content).expect("manifest parses");
    assert_eq!(parsed.exit_status, Some(0));
}

#[test]
fn writing_to_a_missing_destination_is_a_write_error() {
    let (_temp, destination) = temp_destination();
    let missing = destination.join("missing");

    let error =
        write_manifest(&missing, &sample_manifest()).expect_err("missing destination fails");

    assert!(matches!(error, ManifestError::Write { .. }), "{error:?}");
}
