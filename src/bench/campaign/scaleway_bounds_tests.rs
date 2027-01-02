//! Regression tests for failures that must not discard paid work.

use super::*;
use crate::{
    backend::InstanceRequest,
    bench::record::{RunOutcome, RunRole, TreePin},
    sync::RemoteCommandOutput,
};

/// Returns a placeholder tree pin; no workspace is read.
fn tree_pin() -> TreePin {
    TreePin {
        remote: String::from("git@github.com:leynos/mriya.git"),
        commit: String::from("abc"),
        tree_digest: String::from("def"),
        dirty: false,
        size_bytes: 1,
        file_count: 1,
    }
}

/// Returns the attempt whose teardown failed.
fn attempt() -> PlannedAttempt {
    PlannedAttempt {
        workload_id: String::from("cold-build"),
        repetition: 2,
        role: RunRole::Timed,
        provider: String::from("scaleway"),
        product: String::from("DEV1-S"),
        planned_lifetime_nanos: 1,
        estimated_micros: 1,
    }
}

/// Returns a request for the attempt; no provider is contacted.
fn request() -> InstanceRequest {
    InstanceRequest {
        image_label: String::from("ubuntu"),
        instance_type: String::from("DEV1-S"),
        zone: String::from("fr-par-1"),
        project_id: String::from("project"),
        organisation_id: None,
        architecture: String::from("x86_64"),
        volume_id: None,
        boot_volume: crate::boot_volume::BootVolumeRequest::default(),
        cloud_init_user_data: None,
    }
}

#[test]
fn a_teardown_failure_keeps_the_completed_workload() {
    let tree = tree_pin();
    let source = Utf8PathBuf::from("/tmp/bench-source");
    let attempt = attempt();
    let request = request();
    let observer = RecordingObserver::default();
    let context = FailureContext {
        campaign_id: "c",
        attempt: &attempt,
        request: &request,
        source: &source,
        rsync_bin: "rsync",
        tree: &tree,
        observer: &observer,
        started: Instant::now(),
    };
    let finished = ObservedRun {
        output: RemoteCommandOutput {
            exit_code: Some(0),
            stdout: String::new(),
            stderr: String::new(),
            stdout_truncated: false,
            stderr_truncated: false,
        },
        pre_stdout: None,
        pre_stdout_truncated: false,
        post_stdout: None,
        post_stdout_truncated: false,
    };
    let lifecycle = Arc::new(RecordingSink::default());
    let failure = attach_partial(
        attempt_failure(String::from("teardown failed"), &lifecycle),
        &context,
        &finished,
    );
    let partial = failure.partial.expect("the workload measurements survive");
    assert_eq!(partial.run_id, "c/scaleway/DEV1-S/cold-build/2");
    assert_eq!(
        partial.outcome,
        Some(RunOutcome::Completed {
            exit_code: 0,
            correctness_passed: true,
        })
    );
    assert!(!partial.cleanup_verified, "a failed teardown is a doubt");
    assert_eq!(partial.reason, "teardown failed");
}

/// An expiry whose reconciliation sweep fails still names the recovered
/// server, so the residual record can find it.
#[test]
fn an_expired_attempt_names_the_recovered_id_when_the_sweep_fails() {
    let failure = expired_failure(
        Err(String::from("janitor unavailable")),
        vec![String::from("srv-9")],
    );

    assert_eq!(failure.resource_ids, vec![String::from("srv-9")]);
    assert!(failure.allocation_uncertain);
    assert!(
        failure.reason.contains("sweep failed"),
        "{}",
        failure.reason
    );
}

/// Even a clean sweep keeps the created ids: a cancelled create can arrive
/// after the sweep has finished.
#[test]
fn a_clean_expiry_sweep_still_names_the_created_ids() {
    let failure = expired_failure(
        Ok(super::super::ports::SweepReport::default()),
        vec![String::from("srv-9")],
    );

    assert_eq!(failure.resource_ids, vec![String::from("srv-9")]);
    assert!(failure.allocation_uncertain);
}

/// A sweep that could not delete everything names its own residuals, not
/// the older created-id list.
#[test]
fn a_sweep_with_residuals_names_them() {
    let failure = expired_failure(
        Ok(super::super::ports::SweepReport {
            residual_ids: vec![String::from("srv-9")],
        }),
        vec![String::from("srv-8")],
    );

    assert_eq!(failure.resource_ids, vec![String::from("srv-9")]);
    assert!(failure.allocation_uncertain);
}
