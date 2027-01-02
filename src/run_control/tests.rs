//! Unit tests for stop-reason recording, deadlines, and inventory.

use std::{
    future::Future as _,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering as AtomicOrdering},
    },
    task::{Context, Poll, Wake, Waker},
    time::{Duration, Instant},
};

use super::*;

/// The first stop reason wins and is never replaced.
#[test]
fn the_first_stop_reason_is_recorded_once() {
    let control = RunControl::new();

    assert_eq!(
        control.request_stop(StopReason::Interrupted),
        StopReason::Interrupted
    );
    assert_eq!(
        control.request_stop(StopReason::Terminated),
        StopReason::Interrupted
    );
    assert_eq!(control.stop_reason(), Some(StopReason::Interrupted));
    assert_eq!(
        control.request_stop(StopReason::TimedOut),
        StopReason::Interrupted
    );
}

/// Stop reasons map to shell-compatible exit statuses.
#[test]
fn stop_reasons_map_to_shell_statuses() {
    assert_eq!(
        crate::exit_status::stop_exit_status(StopReason::Interrupted),
        130
    );
    assert_eq!(
        crate::exit_status::stop_exit_status(StopReason::Terminated),
        143
    );
    assert_eq!(
        crate::exit_status::stop_exit_status(StopReason::TimedOut),
        124
    );
}

/// Returns an instant a millisecond in the past.
fn past_deadline() -> Instant {
    Instant::now()
        .checked_sub(Duration::from_millis(1))
        .expect("the instant stays representable")
}

/// A passed deadline records a timeout reason.
#[test]
fn a_passed_deadline_records_a_timeout() {
    let control = RunControl::with_deadline(past_deadline());

    assert_eq!(control.poll_stop(), Some(StopReason::TimedOut));
    assert_eq!(control.stop_reason(), Some(StopReason::TimedOut));
}

/// An asynchronous waiter wakes when a stop is requested.
#[tokio::test]
async fn stopped_waits_for_a_requested_stop() {
    let control = RunControl::new();
    let waiter = control.clone();

    let handle = tokio::spawn(async move { waiter.stopped().await });
    let _recorded = control.request_stop(StopReason::Terminated);

    assert_eq!(
        handle.await.expect("waiter should finish"),
        StopReason::Terminated
    );
}

/// Waker that counts how many times it has been woken.
struct CountingWaker {
    /// Number of wake calls observed.
    wakes: Arc<AtomicUsize>,
}

impl Wake for CountingWaker {
    fn wake(self: Arc<Self>) { self.wake_by_ref(); }

    fn wake_by_ref(self: &Arc<Self>) {
        let _previous = self.wakes.fetch_add(1, AtomicOrdering::SeqCst);
    }
}

/// A stop requested after the waiter has been polled pending wakes it.
#[test]
fn stopped_after_pending_wakes_the_waiter() {
    let control = RunControl::new();
    let wake_count = Arc::new(AtomicUsize::new(0));
    let waker = Waker::from(Arc::new(CountingWaker {
        wakes: Arc::clone(&wake_count),
    }));
    let mut waiter = std::pin::pin!(control.stopped());
    let mut context = Context::from_waker(&waker);

    assert!(
        matches!(waiter.as_mut().poll(&mut context), Poll::Pending),
        "no stop is recorded yet"
    );
    let _recorded = control.request_stop(StopReason::Terminated);

    assert!(
        wake_count.load(AtomicOrdering::SeqCst) > 0,
        "request_stop must wake a pending waiter before it is polled again"
    );
    assert_eq!(
        waiter.as_mut().poll(&mut context),
        Poll::Ready(StopReason::Terminated),
        "a stop recorded while pending must complete the waiter"
    );
}

/// The diagnostic summary names the context and every known resource.
#[test]
fn diagnostic_summary_lists_context_and_resources() {
    let control = RunControl::new();
    control.set_run_context("mriya-run-abc", "project-1", "fr-par-1");
    control.record_resource("instance", "srv-1");
    control.record_resource("volume", "vol-1");
    control.record_resource("instance", "srv-1");
    let _recorded = control.request_stop(StopReason::Interrupted);

    let summary =
        crate::presentation::stop::render_diagnostic_summary(&control.diagnostic_snapshot());

    for expected in [
        "interrupted by SIGINT",
        "mriya-run-abc",
        "project-1",
        "fr-par-1",
        "instance srv-1",
        "volume vol-1",
    ] {
        assert!(summary.contains(expected), "missing {expected}: {summary}");
    }
    assert_eq!(control.known_resources().len(), 2);
}

#[test]
fn debug_default_and_signal_inventory_query_basics() {
    let control = RunControl::default();
    assert!(!control.is_stopped());
    assert_eq!(control.signal_count(), 0);
    assert_eq!(control.run_tag(), None);
    assert!(
        crate::presentation::stop::render_diagnostic_summary(&control.diagnostic_snapshot())
            .contains("none")
    );
    let debug = format!("{control:?}");
    assert!(debug.contains("RunControl"), "{debug}");
    assert_eq!(control.record_signal(), 1);
    assert_eq!(control.record_signal(), 2);
    assert_eq!(control.signal_count(), 2);
    assert!(!control.is_stopped());
    control.set_run_context("mriya-run-1", "project", "zone");
    assert_eq!(control.run_tag().as_deref(), Some("mriya-run-1"));
}

#[test]
fn stop_reason_presentation_describes_each_reason() {
    use crate::presentation::stop::{render_stop_label, render_stop_reason};
    assert_eq!(render_stop_label(StopReason::Interrupted), "SIGINT");
    assert_eq!(render_stop_label(StopReason::Terminated), "SIGTERM");
    assert_eq!(render_stop_label(StopReason::TimedOut), "timeout");
    assert_eq!(
        render_stop_reason(StopReason::Interrupted),
        "interrupted by SIGINT"
    );
    assert_eq!(
        render_stop_reason(StopReason::Terminated),
        "terminated by SIGTERM"
    );
    assert_eq!(
        render_stop_reason(StopReason::TimedOut),
        "run timeout reached"
    );
}

#[tokio::test(start_paused = true)]
async fn stopped_waits_until_the_deadline_records_a_timeout() {
    let control = RunControl::with_deadline(Instant::now() + Duration::from_secs(60));
    let waiter = control.clone();
    let handle = tokio::spawn(async move { waiter.stopped().await });

    tokio::time::advance(Duration::from_secs(61)).await;

    assert_eq!(
        handle.await.expect("the waiter should finish"),
        StopReason::TimedOut
    );
    assert_eq!(control.stop_reason(), Some(StopReason::TimedOut));
}

#[tokio::test]
async fn sleep_returns_none_after_its_duration_without_a_stop() {
    let control = RunControl::new();

    let reason = control.sleep(Duration::from_millis(1)).await;

    assert_eq!(reason, None);
    assert_eq!(control.stop_reason(), None);
}

#[tokio::test]
async fn sleep_returns_the_stop_reason_when_already_stopped() {
    let control = RunControl::new();
    let _recorded = control.request_stop(StopReason::Terminated);

    let reason = control.sleep(Duration::from_secs(60)).await;

    assert_eq!(reason, Some(StopReason::Terminated));
}

#[tokio::test]
async fn sleep_wakes_early_when_a_stop_is_requested() {
    let control = RunControl::new();
    let signaller = control.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(10)).await;
        let _recorded = signaller.request_stop(StopReason::Interrupted);
    });

    let reason = control.sleep(Duration::from_secs(60)).await;

    assert_eq!(reason, Some(StopReason::Interrupted));
}

#[tokio::test(start_paused = true)]
async fn sleep_records_a_timeout_when_the_deadline_passes_first() {
    let control = RunControl::with_deadline(Instant::now() + Duration::from_secs(5));

    let reason = control.sleep(Duration::from_secs(60)).await;

    assert_eq!(reason, Some(StopReason::TimedOut));
}

#[test]
fn remaining_reports_none_without_a_deadline_and_saturates_at_zero() {
    let none = RunControl::new();
    assert_eq!(none.remaining(), None);
    let past = RunControl::with_deadline(past_deadline());
    let remaining = past.remaining();
    assert_eq!(remaining, Some(Duration::ZERO));
    assert_eq!(past.poll_stop(), Some(StopReason::TimedOut));
}

#[test]
fn clearing_the_active_group_only_matches_the_registered_registration() {
    let control = RunControl::new();
    // Unregistered sentinel ids exercise the guard without reaching a real
    // child process.
    control.register_active_group(u64::MAX);
    control.clear_active_group(999);
    assert_eq!(
        control.inner.active_child.id.load(Ordering::Acquire),
        u64::MAX
    );
    assert!(!control.stop_active_group());
    control.clear_active_group(u64::MAX);
    assert_eq!(control.inner.active_child.id.load(Ordering::Acquire), 0);
    assert!(!control.stop_active_group());
}

#[test]
fn recording_a_second_resource_of_the_same_kind_is_deduplicated() {
    let control = RunControl::new();
    control.record_resource("instance", "srv-1");
    control.record_resource("instance", "srv-1");
    control.record_resource("volume", "vol-1");

    let resources = control.known_resources();
    assert_eq!(resources.len(), 2, "{resources:?}");
}

#[test]
fn stop_reason_rendering_lives_in_presentation() {
    use crate::presentation::stop::render_stop_reason;

    assert_eq!(
        render_stop_reason(StopReason::TimedOut),
        "run timeout reached"
    );
}
