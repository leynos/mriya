//! Tests for bounded-attempt outcomes the driver maps onto failures.

use std::sync::Arc;

use camino::Utf8PathBuf;

use super::{
    super::scaleway_bounds::{BoundedOutcome, FailureContext},
    tests::{
        CLEAN_SWEEP_SCRIPT,
        FAILING_SWEEP_SCRIPT,
        RESIDUAL_SWEEP_SCRIPT,
        driver_with_scw,
        measurement,
        test_attempt,
        test_driver,
    },
    *,
};
use crate::{
    ObservedRun,
    bench::{
        lifecycle::{LifecycleEvent, LifecycleSink as _, RecordingSink},
        observe::{Observation, RecordingObserver, RunObserver as _},
        record::{PhaseKind, TreePin},
    },
    sync::RemoteCommandOutput,
};

fn observed_run(exit_code: Option<i32>) -> ObservedRun {
    ObservedRun {
        output: RemoteCommandOutput {
            exit_code,
            stdout: String::new(),
            stderr: String::new(),
        },
        pre_stdout: Some(String::from("probe")),
        post_stdout: None,
    }
}

/// Owned inputs shared by the bounded-output scenarios, so each test builds
/// its failure context from one fixture rather than five positional arguments.
struct Fixture {
    /// Temporary directory holding the stub script, when one was created.
    _temporary: Option<tempfile::TempDir>,
    /// Driver under test.
    driver: ScalewayDriver,
    /// The planned attempt.
    attempt: PlannedAttempt,
    /// The provider request built from the driver and attempt.
    request: InstanceRequest,
    /// The workspace whose pin the record carries.
    source: Utf8PathBuf,
    /// The pin taken before the workload ran.
    tree: TreePin,
    /// The phase observations taken so far.
    observer: RecordingObserver,
}

impl Fixture {
    /// Builds a fixture for a driver that needs no sweep script.
    fn plain() -> Self { Self::assemble(None, test_driver()) }

    /// Builds a fixture for a driver whose sweep runs `script`.
    fn with_scw(script: &str) -> Self {
        let (temporary, driver) = driver_with_scw(script);
        Self::assemble(Some(temporary), driver)
    }

    /// Builds a fixture from an optional temporary directory and driver.
    fn assemble(temporary: Option<tempfile::TempDir>, driver: ScalewayDriver) -> Self {
        let attempt = test_attempt();
        let request = driver
            .request("campaign", &attempt)
            .expect("request builds");
        Self {
            _temporary: temporary,
            driver,
            attempt,
            request,
            source: Utf8PathBuf::from("/tmp/mriya-bounds-source"),
            tree: measurement("probe").tree,
            observer: RecordingObserver::default(),
        }
    }

    /// Builds the failure context borrowing this fixture's state.
    fn context(&self) -> FailureContext<'_> {
        FailureContext {
            campaign_id: "campaign",
            attempt: &self.attempt,
            request: &self.request,
            source: &self.source,
            rsync_bin: "rsync",
            tree: &self.tree,
            observer: &self.observer,
            started: Instant::now(),
        }
    }
}

#[test]
fn bounded_output_preserves_a_successful_observation() {
    let fixture = Fixture::plain();
    let driver = &fixture.driver;
    let context = fixture.context();
    let lifecycle = Arc::new(RecordingSink::default());
    let run = observed_run(Some(0));

    let output = driver
        .bounded_output(Ok(run), &lifecycle, &context)
        .expect("a successful observation is returned");

    assert_eq!(output.output.exit_code, Some(0));
    assert_eq!(output.pre_stdout.as_deref(), Some("probe"));
}

#[test]
fn bounded_output_reports_a_failed_attempt_with_its_known_resources() {
    let fixture = Fixture::plain();
    let driver = &fixture.driver;
    let context = fixture.context();
    let lifecycle = Arc::new(RecordingSink::default());
    lifecycle.record(&LifecycleEvent::ResourceCreated {
        provider: String::from("scaleway"),
        resource_id: String::from("srv-1"),
        location: String::from("fr-par-1"),
        product: String::from("DEV1-S"),
    });

    let failure = driver
        .bounded_output(
            Err(BoundedOutcome::Failed(String::from("run failed: boom"))),
            &lifecycle,
            &context,
        )
        .expect_err("a failed attempt is reported");

    assert_eq!(failure.reason, "run failed: boom");
    assert_eq!(failure.resource_ids, vec![String::from("srv-1")]);
    assert!(!failure.allocation_uncertain);
    assert!(failure.partial.is_none());
}

#[test]
fn bounded_output_attaches_measurements_when_teardown_fails() {
    let fixture = Fixture::plain();
    let driver = &fixture.driver;
    let context = fixture.context();
    let lifecycle = Arc::new(RecordingSink::default());
    lifecycle.record(&LifecycleEvent::ResourceCreated {
        provider: String::from("scaleway"),
        resource_id: String::from("srv-1"),
        location: String::from("fr-par-1"),
        product: String::from("DEV1-S"),
    });

    let failure = driver
        .bounded_output(
            Err(BoundedOutcome::TeardownFailed {
                reason: String::from("teardown failed: boom"),
                observed: Box::new(observed_run(Some(0))),
            }),
            &lifecycle,
            &context,
        )
        .expect_err("a failed teardown is reported");

    assert_eq!(failure.reason, "teardown failed: boom");
    assert_eq!(failure.resource_ids, vec![String::from("srv-1")]);
    let partial = failure.partial.expect("partial record");
    assert_eq!(partial.reason, "teardown failed: boom");
    assert_eq!(
        partial.outcome,
        Some(crate::bench::record::RunOutcome::Completed {
            exit_code: 0,
            correctness_passed: true,
        })
    );
    assert!(!partial.cleanup_verified);
}

#[test]
fn bounded_output_expired_attempt_reconciles_with_a_clean_sweep() {
    let fixture = Fixture::with_scw(CLEAN_SWEEP_SCRIPT);
    let driver = &fixture.driver;
    let context = fixture.context();
    let lifecycle = Arc::new(RecordingSink::default());
    lifecycle.record(&LifecycleEvent::ResourceCreated {
        provider: String::from("scaleway"),
        resource_id: String::from("srv-1"),
        location: String::from("fr-par-1"),
        product: String::from("DEV1-S"),
    });

    let failure = driver
        .bounded_output(
            Err(BoundedOutcome::Expired { observed: None }),
            &lifecycle,
            &context,
        )
        .expect_err("an expired attempt is reported");

    assert!(
        failure
            .reason
            .contains("the attempt exceeded its declared lifetime before teardown completed"),
        "{}",
        failure.reason
    );
    assert_eq!(failure.resource_ids, vec![String::from("srv-1")]);
    assert!(failure.allocation_uncertain);
    assert!(failure.partial.is_none());
}

#[test]
fn bounded_output_expired_attempt_reports_residual_sweep_resources() {
    let fixture = Fixture::with_scw(RESIDUAL_SWEEP_SCRIPT);
    let driver = &fixture.driver;
    let context = fixture.context();
    let lifecycle = Arc::new(RecordingSink::default());

    let failure = driver
        .bounded_output(
            Err(BoundedOutcome::Expired { observed: None }),
            &lifecycle,
            &context,
        )
        .expect_err("an expired attempt is reported");

    assert_eq!(failure.resource_ids, vec![String::from("srv-1@fr-par-1")]);
    assert!(
        failure
            .reason
            .contains("could not delete every campaign-tagged resource"),
        "{}",
        failure.reason
    );
    assert!(failure.allocation_uncertain);
}

#[test]
fn bounded_output_expired_attempt_reports_a_sweep_error() {
    let fixture = Fixture::with_scw(FAILING_SWEEP_SCRIPT);
    let driver = &fixture.driver;
    let context = fixture.context();
    let lifecycle = Arc::new(RecordingSink::default());
    lifecycle.record(&LifecycleEvent::ResourceCreated {
        provider: String::from("scaleway"),
        resource_id: String::from("srv-1"),
        location: String::from("fr-par-1"),
        product: String::from("DEV1-S"),
    });

    let failure = driver
        .bounded_output(
            Err(BoundedOutcome::Expired { observed: None }),
            &lifecycle,
            &context,
        )
        .expect_err("an expired attempt is reported");

    assert!(
        failure.reason.contains("sweep failed"),
        "{}",
        failure.reason
    );
    assert_eq!(failure.resource_ids, vec![String::from("srv-1")]);
    assert!(failure.allocation_uncertain);
}

#[test]
fn bounded_output_expired_after_workload_keeps_its_measurements() {
    let fixture = Fixture::with_scw(CLEAN_SWEEP_SCRIPT);
    fixture.observer.observe(Observation::PhaseFinished {
        phase: PhaseKind::Sync,
        duration: std::time::Duration::from_nanos(5),
        succeeded: true,
    });
    let driver = &fixture.driver;
    let context = fixture.context();
    let lifecycle = Arc::new(RecordingSink::default());

    let failure = driver
        .bounded_output(
            Err(BoundedOutcome::Expired {
                observed: Some(Box::new(observed_run(Some(0)))),
            }),
            &lifecycle,
            &context,
        )
        .expect_err("an expired attempt is reported");

    assert!(failure.allocation_uncertain);
    let partial = failure.partial.expect("partial record");
    assert_eq!(partial.phases.len(), 1);
    let phase = partial.phases.first().expect("one phase is recorded");
    assert_eq!(phase.duration_nanos, 5);
}
