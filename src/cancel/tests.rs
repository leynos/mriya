//! Unit tests for cancellation state transitions.

use proptest::prelude::*;

use super::*;

/// Terminator that records how often it ran.
static TERMINATIONS: AtomicU64 = AtomicU64::new(0);
/// Scope the recording terminator was last called with.
static LAST_TERMINATED_SCOPE: AtomicU64 = AtomicU64::new(u64::MAX);

/// Records one termination for `scope`.
fn record_termination(scope: Option<u64>) {
    TERMINATIONS.fetch_add(1, Ordering::SeqCst);
    LAST_TERMINATED_SCOPE.store(scope.unwrap_or(u64::MAX), Ordering::SeqCst);
}

/// Terminator for tests that only need a channel.
const fn no_termination(_scope: Option<u64>) {}

/// Alternates signal kinds so a sequence of published signals is distinct.
const fn alternating_signal(count: u32) -> Signal {
    if count & 1 == 0 {
        Signal::Interrupt
    } else {
        Signal::Terminate
    }
}

#[tokio::test]
async fn cancelling_runs_the_injected_terminator_after_the_state_update() {
    let (handle, cancellation) = CancelHandle::channel(record_termination);
    let scope = cancellation.scope().expect("a channel has a scope");
    let before = TERMINATIONS.load(Ordering::SeqCst);

    handle.cancel(Signal::Interrupt);

    assert!(
        cancellation.is_cancelled(),
        "the terminator must run after the channel update"
    );
    assert_eq!(
        TERMINATIONS.load(Ordering::SeqCst),
        before + 1,
        "the terminator must run once per signal"
    );
    assert_eq!(
        LAST_TERMINATED_SCOPE.load(Ordering::SeqCst),
        scope,
        "the terminator must receive the channel's own scope"
    );
}

#[tokio::test]
async fn a_fresh_channel_is_not_cancelled() {
    let (handle, cancellation) = CancelHandle::channel(no_termination);
    assert!(!cancellation.is_cancelled());
    drop(handle);
    assert!(!cancellation.is_cancelled());
}

#[tokio::test]
async fn cancelling_publishes_the_signal_and_counts_repeats() {
    let (handle, cancellation) = CancelHandle::channel(no_termination);
    handle.cancel(Signal::Interrupt);
    assert!(cancellation.is_cancelled());
    assert_eq!(cancellation.signal(), Some(Signal::Interrupt));
    assert_eq!(cancellation.cancelled().await, Signal::Interrupt);

    handle.cancel(Signal::Terminate);
    assert_eq!(cancellation.signal(), Some(Signal::Terminate));
    assert!(cancellation.state().is_repeated());
}

#[test]
fn repeated_ignores_signals_received_before_it_starts() {
    // `Future` is in the 2024 prelude; only the task types need importing.
    use std::task::{Context, Poll, Waker};

    let (handle, cancellation) = CancelHandle::channel(no_termination);
    handle.cancel(Signal::Interrupt);
    let mut repeated = std::pin::pin!(cancellation.repeated());
    let mut context = Context::from_waker(Waker::noop());

    assert!(
        repeated.as_mut().poll(&mut context).is_pending(),
        "a signal received before the wait started must not resolve it"
    );

    handle.cancel(Signal::Terminate);
    assert!(
        matches!(repeated.as_mut().poll(&mut context), Poll::Ready(())),
        "a signal received after the wait started must resolve it"
    );
}

/// A second signal published after construction resolves the wait even before
/// its first poll.
#[test]
fn a_second_signal_after_construction_interrupts_before_the_first_poll() {
    use std::task::{Context, Poll, Waker};

    let (handle, cancellation) = CancelHandle::channel(no_termination);
    handle.cancel(Signal::Interrupt);
    let mut repeated = std::pin::pin!(cancellation.repeated());
    let mut context = Context::from_waker(Waker::noop());

    handle.cancel(Signal::Terminate);
    assert!(
        matches!(repeated.as_mut().poll(&mut context), Poll::Ready(())),
        "a second signal after construction must resolve without a prior poll"
    );
}

/// Two signals after construction resolve the wait even before the first poll.
#[test]
fn signals_between_construction_and_first_poll_resolve_the_wait() {
    use std::task::{Context, Poll, Waker};

    let (handle, cancellation) = CancelHandle::channel(no_termination);
    let mut repeated = std::pin::pin!(cancellation.repeated());
    let mut context = Context::from_waker(Waker::noop());

    handle.cancel(Signal::Interrupt);
    handle.cancel(Signal::Terminate);
    assert!(
        matches!(repeated.as_mut().poll(&mut context), Poll::Ready(())),
        "two signals after construction must resolve the wait"
    );
}

/// A count increase after the baseline resolves only once a second signal has
/// arrived in total.
#[test]
fn a_signal_after_construction_waits_for_a_second_signal() {
    use std::task::{Context, Poll, Waker};

    let (handle, cancellation) = CancelHandle::channel(no_termination);
    let mut repeated = std::pin::pin!(cancellation.repeated());
    let mut context = Context::from_waker(Waker::noop());

    assert!(
        repeated.as_mut().poll(&mut context).is_pending(),
        "no signal has arrived yet"
    );
    handle.cancel(Signal::Interrupt);
    assert!(
        repeated.as_mut().poll(&mut context).is_pending(),
        "the first signal must not resolve the wait"
    );
    handle.cancel(Signal::Terminate);
    assert!(
        matches!(repeated.as_mut().poll(&mut context), Poll::Ready(())),
        "a second signal must resolve the wait"
    );
}

#[tokio::test(start_paused = true)]
async fn two_signals_before_cleanup_do_not_abort_the_cleanup_that_starts() {
    let (handle, cancellation) = CancelHandle::channel(no_termination);
    handle.cancel(Signal::Interrupt);
    handle.cancel(Signal::Terminate);

    // Virtual time advances as soon as the runtime is otherwise idle, so
    // an immediately-resolved `repeated` would beat this timeout.
    let result = tokio::time::timeout(
        std::time::Duration::from_millis(10),
        cancellation.repeated(),
    )
    .await;

    assert!(
        result.is_err(),
        "signals received before cleanup started must not stop it"
    );
}

#[tokio::test]
async fn an_unattached_cancellation_never_resolves() {
    let cancellation = Cancellation::never();
    assert!(!cancellation.is_cancelled());
    assert_eq!(cancellation.signal(), None);
}

#[tokio::test]
async fn until_cancelled_returns_the_output_when_nothing_interrupts() {
    let (_handle, cancellation) = CancelHandle::channel(no_termination);
    let output = until_cancelled(async { 7 }, &cancellation).await;
    assert_eq!(output, Some(7));
}

#[tokio::test]
async fn until_cancelled_drops_the_future_when_a_signal_arrives() {
    let (handle, cancellation) = CancelHandle::channel(no_termination);
    let awaited = until_cancelled(std::future::pending::<()>(), &cancellation);
    tokio::spawn(async move {
        tokio::task::yield_now().await;
        handle.cancel(Signal::Interrupt);
    });
    assert_eq!(awaited.await, None);
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(64))]

    /// A random interleaving of signal publication and `repeated()` polls
    /// resolves only after the count exceeds the baseline captured at
    /// construction and at least two signals have arrived in total.
    #[test]
    fn repeated_resolves_only_after_the_baseline_and_second_signal(
        before_construction in 0u8..4,
        operations in prop::collection::vec(any::<bool>(), 0..32),
    ) {
        use std::task::{Context, Poll, Waker};

        let (handle, cancellation) = CancelHandle::channel(no_termination);
        let mut count: u32 = 0;
        for _ in 0..before_construction {
            handle.cancel(alternating_signal(count));
            count += 1;
        }
        let baseline = count;
        let mut repeated = std::pin::pin!(cancellation.repeated());
        let mut context = Context::from_waker(Waker::noop());

        for is_signal in operations {
            if is_signal {
                handle.cancel(alternating_signal(count));
                count += 1;
                continue;
            }
            let should_resolve = count > baseline && count >= 2;
            let poll = repeated.as_mut().poll(&mut context);
            if should_resolve {
                prop_assert!(
                    matches!(poll, Poll::Ready(())),
                    "repeated() must resolve: count={}, baseline={}",
                    count,
                    baseline
                );
                return Ok(());
            }
            prop_assert!(
                poll.is_pending(),
                "repeated() must stay pending: count={}, baseline={}",
                count,
                baseline
            );
        }

        let should_resolve = count > baseline && count >= 2;
        let poll = repeated.as_mut().poll(&mut context);
        if should_resolve {
            prop_assert!(
                matches!(poll, Poll::Ready(())),
                "repeated() must resolve: count={}, baseline={}",
                count,
                baseline
            );
        } else {
            prop_assert!(
                poll.is_pending(),
                "repeated() must stay pending: count={}, baseline={}",
                count,
                baseline
            );
        }
    }
}
