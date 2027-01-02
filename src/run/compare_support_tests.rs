//! Compare validation and wrapper-classification tests.

use std::{
    sync::Arc,
    time::{Duration, Instant},
};

use camino::Utf8Path;
use rstest::rstest;

use super::{
    authenticated_outcome,
    earliest_deadline,
    validate_arms,
    validate_deadline_capability,
    validate_deadlines,
};
use crate::{
    backend::InstanceRequest,
    run::{
        MonotonicClock,
        RunGate,
        RunOrchestrator,
        RunStop,
        destination::{ArmDestinations, validate_arm_destinations},
    },
    sync::{RemoteCommandOutput, SyncConfig, Syncer, WrapperChannel, WrapperOutcome},
    test_support::ScriptedRunner,
};

/// Builds a remote result and the channel that produced it.
fn classify(code: Option<i32>, stderr: &str, wrapper: WrapperOutcome) -> WrapperOutcome {
    let output = RemoteCommandOutput {
        exit_code: code,
        stdout: String::new(),
        stderr: stderr.to_owned(),
        wrapper,
    };
    let channel = WrapperChannel {
        command: String::new(),
        deadline_marker: String::from("deadline-nonce"),
        failure_marker: String::from("failure-nonce"),
    };
    authenticated_outcome(&output, &channel)
}

/// Returns the message of an invalid-comparison error.
fn invalid_message(result: Result<(), crate::run::RunError<std::io::Error>>) -> String {
    match result {
        Err(
            crate::run::RunError::InvalidCompare { message }
            | crate::run::RunError::InvalidDestination { message },
        ) => message,
        other => panic!("expected an invalid comparison or destination, got {other:?}"),
    }
}

/// An instance request with the given cache volume.
fn request(volume_id: Option<&str>) -> InstanceRequest {
    InstanceRequest {
        image_label: String::from("ubuntu"),
        instance_type: String::from("DEV1-S"),
        zone: String::from("fr-par-1"),
        project_id: String::from("project"),
        organisation_id: None,
        architecture: String::from("x86_64"),
        volume_id: volume_id.map(str::to_owned),
        boot_volume: crate::boot_volume::BootVolumeRequest::default(),
        cloud_init_user_data: None,
        run_id: None,
        expires_at_unix_seconds: None,
    }
}

#[rstest]
#[case::deadline_marker(
    Some(251),
    "deadline-nonce",
    WrapperOutcome::WorkloadFinished,
    WrapperOutcome::DeadlineExceeded
)]
#[case::failure_marker(
    Some(252),
    "failure-nonce",
    WrapperOutcome::WorkloadFinished,
    WrapperOutcome::WrapperFailed
)]
#[case::workload_sentinel_without_marker(
    Some(251),
    "",
    WrapperOutcome::WorkloadFinished,
    WrapperOutcome::WorkloadFinished
)]
#[case::syncer_wrapper_wins(
    Some(251),
    "",
    WrapperOutcome::DeadlineExceeded,
    WrapperOutcome::DeadlineExceeded
)]
fn classification_uses_the_authenticated_wrapper(
    #[case] code: Option<i32>,
    #[case] stderr: &str,
    #[case] wrapper: WrapperOutcome,
    #[case] expected: WrapperOutcome,
) {
    assert_eq!(classify(code, stderr, wrapper), expected);
}

#[rstest]
#[case::same("/mriya", "/mriya", true)]
#[case::arm_below_mount("/mriya", "/mriya/cargo", true)]
#[case::mount_below_arm("/mriya/cargo", "/mriya", true)]
#[case::sibling("/mriya", "/work", false)]
#[case::shared_prefix("/mriya", "/mriya-other", false)]
#[case::parent_component_up("/tmp/../mriya/baseline", "/mriya", true)]
#[case::parent_component_down("/mriya/../work", "/mriya", false)]
#[case::curdir_component("/mriya/./cargo", "/mriya", true)]
fn overlap_is_component_wise(#[case] first: &str, #[case] second: &str, #[case] expected: bool) {
    assert_eq!(
        crate::sync::paths_overlap(Utf8Path::new(first), Utf8Path::new(second)),
        expected
    );
}

#[rstest]
#[case::four_pairs(&["a", "b"], 4, "at least five alternating pairs")]
#[case::one_arm(&["a"], 5, "exactly two arms")]
#[case::three_arms(&["a", "b", "c"], 5, "exactly two arms")]
#[case::unsafe_name(&["a", "bad name"], 5, "must contain only ASCII")]
#[case::duplicate_names(&["a", "a"], 5, "must be unique")]
fn arm_validation_rejects_unusable_arm_sets(
    #[case] arms: &[&str],
    #[case] pairs: u32,
    #[case] expected: &str,
) {
    let message = invalid_message(validate_arms(arms, pairs));
    assert!(message.contains(expected), "{message}");
}

#[test]
fn arm_validation_accepts_two_distinct_safe_names() {
    let result: Result<(), crate::run::RunError<std::io::Error>> =
        validate_arms(&["baseline", "candidate-2"], 5);

    assert!(result.is_ok(), "{result:?}");
}

#[rstest]
#[case::arm_below_mount("/mriya", "/mriya/baseline", true)]
#[case::arm_at_mount("/mriya", "/mriya", true)]
#[case::sibling_outside("/mriya", "/work/baseline", false)]
#[case::arm_below_mount_via_parent("/mriya", "/tmp/../mriya/baseline", true)]
#[case::arm_at_mount_via_parent("/mriya", "/tmp/../mriya", true)]
#[case::mount_below_arm("/mriya/baseline", "/mriya", true)]
fn arm_destinations_may_not_overlap_the_cache_mount(
    #[case] mount: &str,
    #[case] remote_path: &str,
    #[case] is_rejected: bool,
) {
    let destinations = ArmDestinations {
        remote_path: Utf8Path::new(remote_path),
        cache_mount: Utf8Path::new(mount),
    };

    let result = validate_arm_destinations::<std::io::Error>(
        destinations,
        &request(Some("vol-cache")),
        &["baseline", "candidate"],
    );

    if is_rejected {
        let message = invalid_message(result);
        assert!(message.contains("overlaps the cache mount"), "{message}");
    } else {
        assert!(result.is_ok(), "{result:?}");
    }
}

#[test]
fn arm_destinations_skip_the_cache_check_without_a_cache_volume() {
    let destinations = ArmDestinations {
        remote_path: Utf8Path::new("/mriya"),
        cache_mount: Utf8Path::new("/mriya"),
    };

    let result: Result<(), crate::run::RunError<std::io::Error>> =
        validate_arm_destinations(destinations, &request(None), &["baseline", "candidate"]);

    assert!(result.is_ok(), "{result:?}");
}

#[test]
fn sibling_arms_under_one_remote_path_do_not_overlap() {
    let destinations = ArmDestinations {
        remote_path: Utf8Path::new("/work"),
        cache_mount: Utf8Path::new("/mriya"),
    };

    let result: Result<(), crate::run::RunError<std::io::Error>> =
        validate_arm_destinations(destinations, &request(None), &["baseline", "candidate"]);

    assert!(result.is_ok(), "{result:?}");
}

#[rstest]
#[case::later_syncer_deadline(Some(20), Some(10), Some("later than the comparison"))]
#[case::equal_deadlines(Some(10), Some(10), None)]
#[case::earlier_syncer_deadline(Some(5), Some(10), None)]
#[case::no_syncer_deadline(None, Some(10), Some("no command deadline"))]
#[case::no_invocation_deadline(Some(20), None, None)]
fn deadline_validation_rejects_a_syncer_that_outlives_the_comparison(
    #[case] syncer_seconds: Option<u64>,
    #[case] invocation_seconds: Option<u64>,
    #[case] expected_error: Option<&str>,
) {
    let now = std::time::Instant::now();
    let syncer = syncer_seconds.map(|seconds| now + std::time::Duration::from_secs(seconds));
    let invocation =
        invocation_seconds.map(|seconds| now + std::time::Duration::from_secs(seconds));

    let result: Result<(), crate::run::RunError<std::io::Error>> =
        validate_deadlines(syncer, invocation);

    if let Some(expected) = expected_error {
        let message = invalid_message(result);
        assert!(message.contains(expected), "{message}");
    } else {
        assert!(result.is_ok(), "{result:?}");
    }
}

#[rstest]
#[case::gate_later_than_request(Some(20), Some(10), 10)]
#[case::gate_earlier_than_request(Some(5), Some(10), 5)]
#[case::only_gate(Some(15), None, 15)]
#[case::only_request(None, Some(12), 12)]
fn the_earlier_deadline_bounds_the_comparison(
    #[case] gate_seconds: Option<u64>,
    #[case] request_seconds: Option<u64>,
    #[case] expected_seconds: u64,
) {
    let now = std::time::Instant::now();
    let gate = gate_seconds.map(|seconds| now + std::time::Duration::from_secs(seconds));
    let request = request_seconds.map(|seconds| now + std::time::Duration::from_secs(seconds));

    let deadline = earliest_deadline(gate, request).expect("one bound should be present");

    assert_eq!(
        deadline,
        now + std::time::Duration::from_secs(expected_seconds)
    );
}

#[test]
fn no_bound_means_no_comparison_deadline() {
    assert_eq!(earliest_deadline(None, None), None);
}

#[rstest]
#[case::syncer_midway(15, true)]
#[case::syncer_within_request(8, false)]
fn a_syncer_deadline_is_checked_against_the_earlier_request_expiry(
    #[case] syncer_seconds: u64,
    #[case] is_rejected: bool,
) {
    let now = std::time::Instant::now();
    let gate = now + std::time::Duration::from_secs(20);
    let request_expiry = now + std::time::Duration::from_secs(10);
    let syncer = now + std::time::Duration::from_secs(syncer_seconds);
    let comparison = earliest_deadline(Some(gate), Some(request_expiry));

    let result: Result<(), crate::run::RunError<std::io::Error>> =
        validate_deadlines(Some(syncer), comparison);

    if is_rejected {
        let message = invalid_message(result);
        assert!(message.contains("later than the comparison"), "{message}");
    } else {
        assert!(result.is_ok(), "{result:?}");
    }
}

/// A bounded comparison needs a runner that honours the deadline.
#[rstest]
#[case::bounded_with_deadline_runner(true, Some(10), false)]
#[case::bounded_without_deadline_runner(false, Some(10), true)]
#[case::unbounded_without_deadline_runner(false, None, false)]
#[case::unbounded_with_deadline_runner(true, None, false)]
fn deadline_capability_rejects_a_runner_that_ignores_the_bound(
    #[case] supports_deadlines: bool,
    #[case] deadline_seconds: Option<u64>,
    #[case] is_rejected: bool,
) {
    let deadline = deadline_seconds
        .map(|seconds| std::time::Instant::now() + std::time::Duration::from_secs(seconds));

    let result: Result<(), crate::run::RunError<std::io::Error>> =
        validate_deadline_capability(supports_deadlines, deadline);

    if is_rejected {
        let message = invalid_message(result);
        assert!(message.contains("ignores deadlines"), "{message}");
    } else {
        assert!(result.is_ok(), "{result:?}");
    }
}

/// A monotonic source fixed at one instant.
#[derive(Debug)]
struct FixedMonotonic(Instant);

impl MonotonicClock for FixedMonotonic {
    fn now(&self) -> Instant { self.0 }
}

/// Builds an orchestrator whose gate reads a fixed monotonic instant.
fn orchestrator_at(
    now: Instant,
    deadline: Option<Instant>,
) -> RunOrchestrator<crate::run::phases_tests::UnusedBackend, ScriptedRunner> {
    let config = SyncConfig {
        rsync_bin: String::from("rsync"),
        ssh_bin: String::from("ssh"),
        ssh_user: String::from("ubuntu"),
        remote_path: String::from("/remote/path"),
        ssh_batch_mode: true,
        ssh_strict_host_key_checking: false,
        ssh_known_hosts_file: String::from("/dev/null"),
        ssh_identity_file: None,
        volume_mount_path: String::from("/mriya"),
        route_build_caches: false,
        create_cache_directories: false,
    };
    let syncer = Syncer::new(config, ScriptedRunner::new()).expect("the syncer should build");
    let gate =
        RunGate::new(deadline, None).with_shared_monotonic_clock(Arc::new(FixedMonotonic(now)));
    RunOrchestrator::new(crate::run::phases_tests::UnusedBackend, syncer).with_gate(gate)
}

#[test]
fn stop_now_reads_the_gate_monotonic_clock() {
    let now = Instant::now();
    let future = now + Duration::from_secs(30);
    let past = now
        .checked_sub(Duration::from_secs(1))
        .expect("a past instant");

    let before = orchestrator_at(now, None);
    assert_eq!(
        before.stop_now(Some(future)),
        None,
        "a deadline in the future must not stop at the fixed instant"
    );
    assert_eq!(
        before.stop_now(Some(past)),
        Some(RunStop::Expired),
        "a deadline in the past must stop at the fixed instant"
    );
}
