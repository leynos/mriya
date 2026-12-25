//! Unit tests for the provisioned-instance scope.
//!
//! These tests exercise the scope with closures only, so they prove the
//! structural guarantee without a backend, an SSH call, or a provider.

use std::{
    fmt,
    sync::{Arc, Mutex},
};

use rstest::{fixture, rstest};

use super::{ProvisionedFailure, TeardownCause, release, run_or_destroy, with_provisioned};
use crate::backend::InstanceHandle;

/// One teardown attempt the test's closure recorded.
#[derive(Clone, Debug, Eq, PartialEq)]
struct Recorded {
    /// The identifier of the handle the teardown consumed.
    id: String,
    /// Why the scope said teardown was running.
    cause: TeardownCause,
}

/// Collects teardown attempts so a test can assert exact counts and identity.
#[derive(Clone, Debug, Default)]
struct Recorder {
    /// Attempts recorded so far.
    attempts: Arc<Mutex<Vec<Recorded>>>,
}

impl Recorder {
    /// Returns the attempts in call order.
    fn attempts(&self) -> Vec<Recorded> {
        self.attempts
            .lock()
            .expect("the recorder lock should not be poisoned")
            .clone()
    }

    /// Records one attempt, optionally reporting the supplied failure.
    fn record(
        &self,
        handle: InstanceHandle,
        cause: TeardownCause,
        failure: Option<TeardownFailure>,
    ) -> Result<(), TeardownFailure> {
        self.attempts
            .lock()
            .expect("the recorder lock should not be poisoned")
            .push(Recorded {
                id: handle.id,
                cause,
            });
        failure.map_or(Ok(()), Err)
    }
}

/// A work failure whose text a test can assert survives error mapping.
#[derive(Debug)]
struct WorkFailure(&'static str);

impl fmt::Display for WorkFailure {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result { formatter.write_str(self.0) }
}

/// A teardown failure whose text a test can assert reaches the caller.
#[derive(Debug)]
struct TeardownFailure(&'static str);

impl fmt::Display for TeardownFailure {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result { formatter.write_str(self.0) }
}

/// Builds the instance handle the tests hand to the scope.
fn instance(id: &str) -> InstanceHandle {
    InstanceHandle {
        id: id.to_owned(),
        zone: String::from("test-zone"),
        boot_volume: None,
        provisioned: None,
    }
}

/// Fails the second step of a two-step work closure.
fn later_step(_value: u32) -> Result<u32, WorkFailure> { Err(WorkFailure("later step failed")) }

/// A recorder and its teardown-side clone, isolated per test.
#[fixture]
fn recorders() -> (Recorder, Recorder) {
    let recorder = Recorder::default();
    (recorder.clone(), recorder)
}

#[rstest]
#[tokio::test]
async fn successful_work_hands_the_handle_back_without_teardown(recorders: (Recorder, Recorder)) {
    let (recorder, teardown_recorder) = recorders;

    let mut teardown = async |handle, cause| teardown_recorder.record(handle, cause, None);
    let result = run_or_destroy(
        instance("srv-1"),
        async |_handle: &InstanceHandle| Ok::<u32, WorkFailure>(7),
        &mut teardown,
    )
    .await;

    let (handle, value) = result.expect("the work should succeed");
    assert_eq!(value, 7, "the work value should be returned");
    assert_eq!(handle.id, "srv-1", "the same handle should come back");
    assert!(
        recorder.attempts().is_empty(),
        "successful work must not tear the instance down"
    );
}

#[rstest]
#[tokio::test]
async fn with_provisioned_destroys_once_after_successful_work(recorders: (Recorder, Recorder)) {
    let (recorder, teardown_recorder) = recorders;

    let value = with_provisioned::<u32, WorkFailure, TeardownFailure, _, _>(
        instance("srv-1"),
        async |_handle: &InstanceHandle| Ok(42),
        async |handle, cause| teardown_recorder.record(handle, cause, None),
    )
    .await
    .expect("both closures should succeed");

    assert_eq!(value, 42, "the work value should be returned");
    assert_eq!(
        recorder.attempts(),
        vec![Recorded {
            id: String::from("srv-1"),
            cause: TeardownCause::WorkSucceeded,
        }],
        "the composed scope must destroy the handle exactly once"
    );
}

#[rstest]
#[tokio::test]
async fn failed_work_tears_the_handle_down_exactly_once(recorders: (Recorder, Recorder)) {
    let (recorder, teardown_recorder) = recorders;

    let mut teardown = async |handle, cause| teardown_recorder.record(handle, cause, None);
    let result = run_or_destroy(
        instance("srv-1"),
        async |_handle: &InstanceHandle| Err::<u32, WorkFailure>(WorkFailure("work broke")),
        &mut teardown,
    )
    .await;

    result.expect_err("the work should fail");
    assert_eq!(
        recorder.attempts(),
        vec![Recorded {
            id: String::from("srv-1"),
            cause: TeardownCause::WorkFailed,
        }],
        "teardown must consume the created handle exactly once"
    );
}

#[rstest]
#[tokio::test]
async fn a_work_failure_and_a_teardown_failure_are_both_reported(recorders: (Recorder, Recorder)) {
    let (_, teardown_recorder) = recorders;

    let result = with_provisioned::<u32, WorkFailure, TeardownFailure, _, _>(
        instance("srv-1"),
        async |_handle: &InstanceHandle| Err(WorkFailure("work broke")),
        async |handle, cause| {
            teardown_recorder.record(handle, cause, Some(TeardownFailure("cleanup broke")))
        },
    )
    .await;

    let failure = result.expect_err("both closures should fail");
    let mapped = failure.into_error(
        |teardown, error| {
            let note = teardown.map(ToString::to_string);
            format!("{note:?}|{error}")
        },
        |_completed, _error| String::from("unexpected teardown-only failure"),
    );

    assert_eq!(
        mapped, "Some(\"cleanup broke\")|work broke",
        "the primary error and the teardown outcome must both survive"
    );
}

#[rstest]
#[tokio::test]
async fn a_teardown_failure_after_success_preserves_the_completed_value(
    recorders: (Recorder, Recorder),
) {
    let (_, teardown_recorder) = recorders;

    let result = with_provisioned::<u32, WorkFailure, TeardownFailure, _, _>(
        instance("srv-1"),
        async |_handle: &InstanceHandle| Ok(42),
        async |handle, cause| {
            teardown_recorder.record(handle, cause, Some(TeardownFailure("cleanup broke")))
        },
    )
    .await;

    let failure = result.expect_err("teardown should fail");
    let mapped = failure.into_error(
        |_teardown, _error| String::from("unexpected work failure"),
        |completed, error| format!("{completed}:{error}"),
    );

    assert_eq!(
        mapped, "42:cleanup broke",
        "the completed value must reach the teardown-failure mapping"
    );
}

#[rstest]
#[tokio::test]
async fn a_failure_at_a_later_step_still_tears_down_once(recorders: (Recorder, Recorder)) {
    let (recorder, teardown_recorder) = recorders;

    let mut teardown = async |handle, cause| teardown_recorder.record(handle, cause, None);
    let result = run_or_destroy(
        instance("srv-1"),
        async |_handle: &InstanceHandle| {
            let first = Ok::<u32, WorkFailure>(1)?;
            let second = later_step(first)?;
            Ok::<u32, WorkFailure>(first + second)
        },
        &mut teardown,
    )
    .await;

    result.expect_err("the later step should fail");
    assert_eq!(
        recorder.attempts().len(),
        1,
        "a later `?` must not skip or duplicate teardown"
    );
    assert_eq!(
        recorder
            .attempts()
            .first()
            .map(|recorded| recorded.id.as_str()),
        Some("srv-1"),
        "teardown must consume the created handle"
    );
}

#[rstest]
#[tokio::test]
async fn release_tears_down_an_already_completed_attempt(recorders: (Recorder, Recorder)) {
    let (recorder, teardown_recorder) = recorders;

    let mut teardown = async |handle, cause| teardown_recorder.record(handle, cause, None);
    release(instance("srv-1"), &mut teardown)
        .await
        .expect("release should succeed");

    assert_eq!(
        recorder.attempts(),
        vec![Recorded {
            id: String::from("srv-1"),
            cause: TeardownCause::WorkSucceeded,
        }],
        "release destroys exactly the handle it was given"
    );
}

#[rstest]
#[tokio::test]
async fn release_reports_a_teardown_failure_as_the_only_failure(recorders: (Recorder, Recorder)) {
    let (_, teardown_recorder) = recorders;

    let mut teardown = async |handle, cause| {
        teardown_recorder.record(handle, cause, Some(TeardownFailure("cleanup broke")))
    };
    let failure = release(instance("srv-1"), &mut teardown)
        .await
        .expect_err("the teardown should fail");

    let mapped: Result<(), String> = failure.into_error(
        |_teardown, impossible: std::convert::Infallible| match impossible {},
        |(), error| Err(error.to_string()),
    );
    assert_eq!(
        mapped,
        Err(String::from("cleanup broke")),
        "release has no primary error, so the teardown outcome is reported alone"
    );
}

#[test]
fn provisioned_failure_is_debug() {
    let failure: ProvisionedFailure<u32, WorkFailure, TeardownFailure> =
        ProvisionedFailure::WorkFailed {
            error: WorkFailure("work broke"),
            teardown: None,
        };
    assert!(
        format!("{failure:?}").contains("work broke"),
        "the failure should expose its cause for diagnostics"
    );
}
