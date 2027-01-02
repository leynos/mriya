//! Tests for measurement annotation and prepared-attempt handling.

use std::{
    sync::Arc,
    time::{Duration, Instant},
};

use anyhow::{Result, ensure};
use camino::Utf8PathBuf;
use rstest::rstest;

use super::{MeasurementSeams, PreparedAttempt, annotate_failure, attempt_deadline};
use crate::{
    ObservedRun,
    backend::InstanceRequest,
    bench::{
        campaign::{
            PlannedAttempt,
            test_repository::{TestRepository, repository},
            tree_pin::tree_pin,
        },
        lifecycle::{LifecycleEvent, LifecycleSink as _, RecordingSink},
        observe::{Observation, RecordingObserver, RunObserver as _},
        record::{PhaseKind, TreePin},
    },
    sync::RemoteCommandOutput,
};

fn attempt(workload_id: &str) -> PlannedAttempt {
    PlannedAttempt {
        workload_id: workload_id.to_owned(),
        repetition: 1,
        role: crate::bench::record::RunRole::Timed,
        provider: String::from("scaleway"),
        product: String::from("DEV1-S"),
        planned_lifetime_nanos: 5_000_000_000,
        estimated_micros: 1,
    }
}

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

fn prepared(source: Utf8PathBuf, tree: TreePin, rsync_bin: &str) -> PreparedAttempt {
    PreparedAttempt {
        source,
        tree,
        command: vec![String::from("timeout")],
        rendered: String::from("timeout"),
        runtime: tokio::runtime::Runtime::new().expect("runtime"),
        rsync_bin: rsync_bin.to_owned(),
    }
}

fn observed(pre_stdout: Option<&str>, exit_code: Option<i32>) -> ObservedRun {
    ObservedRun {
        output: RemoteCommandOutput {
            exit_code,
            stdout: String::from("out"),
            stderr: String::from("err"),
        },
        pre_stdout: pre_stdout.map(str::to_owned),
        post_stdout: None,
    }
}

#[test]
fn annotate_failure_appends_elapsed_time_and_completed_phases() {
    let observer = RecordingObserver::default();
    observer.observe(Observation::PhaseStarted(PhaseKind::Allocate));
    observer.observe(Observation::PhaseFinished {
        phase: PhaseKind::Sync,
        duration: Duration::from_nanos(5),
        succeeded: true,
    });
    let started = Instant::now();
    let failure = annotate_failure(
        super::super::ports::AttemptFailure::without_resources("run failed"),
        started,
        &observer,
    );

    assert!(
        failure.reason.starts_with("run failed; measured "),
        "{}",
        failure.reason
    );
    assert!(
        failure
            .reason
            .ends_with(" completed phase observations before the failure"),
        "{}",
        failure.reason
    );
}

#[test]
fn prepared_attempt_new_reports_an_unknown_workload() {
    let Err(error) = PreparedAttempt::new(&attempt("unknown-workload"), "rsync") else {
        panic!("an unknown workload cannot be prepared");
    };

    assert!(
        error.reason.contains("unknown workload"),
        "{}",
        error.reason
    );
    assert!(error.resource_ids.is_empty(), "{error:?}");
    assert!(!error.allocation_uncertain);
}

#[test]
fn prepared_attempt_new_bounds_the_command_with_the_attempt_lifetime() {
    let planned = attempt("cold-build");
    let prepared = PreparedAttempt::new(&planned, "rsync").expect("a known workload prepares");

    assert_eq!(
        prepared.command.first().map(String::as_str),
        Some("timeout")
    );
    assert!(
        prepared.command.iter().any(|arg| arg == "5"),
        "{:?}",
        prepared.command
    );
    assert!(
        prepared
            .rendered
            .starts_with("timeout --signal=TERM --kill-after=30 5"),
        "{}",
        prepared.rendered
    );
    assert_eq!(
        prepared.source,
        super::current_directory().expect("working directory")
    );
}

#[test]
fn prepared_attempt_finish_requires_probe_output() {
    let source = Utf8PathBuf::from("/tmp/mriya-unused-source");
    let tree = TreePin {
        remote: String::new(),
        commit: String::from("abc"),
        tree_digest: String::from("def"),
        dirty: false,
        size_bytes: 1,
        file_count: 1,
    };
    let attempt = attempt("cold-build");
    let request = request();
    let observer = RecordingObserver::default();
    let lifecycle = Arc::new(RecordingSink::default());
    let seams = MeasurementSeams {
        observer: &observer,
        lifecycle: &lifecycle,
        campaign_id: "campaign",
        attempt: &attempt,
        request: &request,
    };

    let Err(error) = prepared(source, tree, "rsync").finish(observed(None, Some(0)), 10, &seams)
    else {
        panic!("a missing probe output fails the attempt");
    };

    assert_eq!(error.reason, "the pre-workload probe produced no output");
    assert!(error.resource_ids.is_empty(), "{error:?}");
    assert!(error.partial.is_none());
}

#[rstest]
fn prepared_attempt_finish_verifies_an_unchanged_tree_and_returns_measurement(
    #[from(repository)] repository_result: std::result::Result<TestRepository, String>,
) -> Result<()> {
    let repository = repository_result.map_err(anyhow::Error::msg)?;
    let source = repository.path().clone();
    let tree = tree_pin(&source, "rsync").map_err(anyhow::Error::msg)?;
    let attempt = attempt("cold-build");
    let request = request();
    let observer = RecordingObserver::default();
    observer.observe(Observation::PhaseFinished {
        phase: PhaseKind::Sync,
        duration: Duration::from_nanos(7),
        succeeded: true,
    });
    let lifecycle = Arc::new(RecordingSink::default());
    lifecycle.record(&LifecycleEvent::ResourceCreated {
        provider: String::from("scaleway"),
        resource_id: String::from("srv-1"),
        location: String::from("fr-par-1"),
        product: String::from("DEV1-S"),
    });
    let seams = MeasurementSeams {
        observer: &observer,
        lifecycle: &lifecycle,
        campaign_id: "campaign",
        attempt: &attempt,
        request: &request,
    };

    let measurement = match prepared(source, tree.clone(), "rsync").finish(
        observed(Some("probe"), Some(3)),
        123,
        &seams,
    ) {
        Ok(measurement) => measurement,
        Err(failure) => anyhow::bail!("{}", failure.reason),
    };

    ensure!(measurement.tree == tree);
    ensure!(measurement.total_nanos == 123);
    ensure!(measurement.probe_stdout == "probe");
    ensure!(measurement.output.exit_code == Some(3));
    ensure!(measurement.observations.len() == 1);
    ensure!(measurement.resource_ids == vec![String::from("srv-1")]);
    Ok(())
}

#[rstest]
fn prepared_attempt_finish_reports_a_changed_tree_as_a_measured_failure(
    #[from(repository)] repository_result: std::result::Result<TestRepository, String>,
) -> Result<()> {
    let repository = repository_result.map_err(anyhow::Error::msg)?;
    let source = repository.path().clone();
    let tree = tree_pin(&source, "rsync").map_err(anyhow::Error::msg)?;
    repository
        .dir()
        .write("README.md", "changed")
        .map_err(|error| anyhow::Error::msg(error.to_string()))?;
    let attempt = attempt("cold-build");
    let request = request();
    let observer = RecordingObserver::default();
    let lifecycle = Arc::new(RecordingSink::default());
    lifecycle.record(&LifecycleEvent::ResourceCreated {
        provider: String::from("scaleway"),
        resource_id: String::from("srv-1"),
        location: String::from("fr-par-1"),
        product: String::from("DEV1-S"),
    });
    let seams = MeasurementSeams {
        observer: &observer,
        lifecycle: &lifecycle,
        campaign_id: "campaign",
        attempt: &attempt,
        request: &request,
    };

    let Err(failure) =
        prepared(source, tree, "rsync").finish(observed(Some("probe"), Some(0)), 123, &seams)
    else {
        anyhow::bail!("a changed tree cannot produce a complete record");
    };

    ensure!(
        failure.reason.contains("working tree changed"),
        "{}",
        failure.reason
    );
    ensure!(failure.resource_ids == vec![String::from("srv-1")]);
    ensure!(!failure.allocation_uncertain);
    let partial = failure.partial.expect("partial record");
    ensure!(partial.reason == failure.reason);
    Ok(())
}

#[rstest]
fn prepared_attempt_finish_reports_an_unpinnable_tree_as_uncertain(
    #[from(repository)] repository_result: std::result::Result<TestRepository, String>,
) -> Result<()> {
    let repository = repository_result.map_err(anyhow::Error::msg)?;
    let source = repository.path().clone();
    let tree = tree_pin(&source, "rsync").map_err(anyhow::Error::msg)?;
    let attempt = attempt("cold-build");
    let request = request();
    let observer = RecordingObserver::default();
    let lifecycle = Arc::new(RecordingSink::default());
    let seams = MeasurementSeams {
        observer: &observer,
        lifecycle: &lifecycle,
        campaign_id: "campaign",
        attempt: &attempt,
        request: &request,
    };

    let Err(failure) = prepared(source, tree, "/nonexistent/mriya-rsync-binary").finish(
        observed(Some("probe"), Some(0)),
        123,
        &seams,
    ) else {
        anyhow::bail!("an unpinnable tree cannot produce a complete record");
    };

    ensure!(
        failure
            .reason
            .contains("could not be re-pinned after the workload"),
        "{}",
        failure.reason
    );
    ensure!(failure.allocation_uncertain);
    let partial = failure.partial.expect("partial record");
    ensure!(partial.reason == failure.reason);
    Ok(())
}

#[test]
fn attempt_deadline_rejects_a_lifetime_beyond_the_representable_range() {
    let start = Instant::now();
    let mut low = Duration::ZERO;
    let mut high = Duration::from_secs(u64::MAX);
    let far = if start.checked_add(high).is_some() {
        start
            .checked_add(high)
            .expect("the largest representable instant")
    } else {
        for _ in 0..96 {
            let gap = high
                .checked_sub(low)
                .expect("the upper bound starts above the lower bound");
            let mid = low + gap / 2;
            if start.checked_add(mid).is_some() {
                low = mid;
            } else {
                high = mid;
            }
        }
        start
            .checked_add(low)
            .expect("the largest representable instant")
    };
    let error = attempt_deadline(far, u64::MAX)
        .expect_err("the lifetime cannot fit past the platform maximum");

    assert!(
        error.reason.contains("too long to represent"),
        "{}",
        error.reason
    );
    assert!(error.resource_ids.is_empty(), "{error:?}");
    assert!(error.partial.is_none());
}
