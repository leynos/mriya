//! Signal-driven cancellation shared by the run and init orchestrators.
//!
//! A [`Cancellation`] is a cloneable view of one watch channel. Orchestrators
//! race their awaited steps against [`Cancellation::cancelled`] and check
//! [`Cancellation::is_cancelled`] between steps, so a SIGINT or SIGTERM still
//! reaches ownership-aware cleanup. A second signal during cleanup is exposed
//! separately, because it asks mriya to stop cleaning and leave the rest to
//! `mriya recover`.

use std::{
    future::{Future, pending},
    sync::atomic::{AtomicU64, Ordering},
};

use tokio::sync::watch;

use crate::sync::kill_active_children;

/// Identifier source for operation scopes, unique within the process.
static NEXT_SCOPE: AtomicU64 = AtomicU64::new(1);

/// Signal that requested cancellation.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Signal {
    /// SIGINT, conventionally from Ctrl+C.
    Interrupt,
    /// SIGTERM, conventionally from a service manager.
    Terminate,
}

impl Signal {
    /// Returns the conventional shell exit status for this signal.
    #[must_use]
    pub const fn exit_code(self) -> i32 {
        match self {
            Self::Interrupt => 130,
            Self::Terminate => 143,
        }
    }

    /// Returns the signal name used in messages.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Interrupt => "SIGINT",
            Self::Terminate => "SIGTERM",
        }
    }
}

/// Value published through the cancellation channel.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct CancelState {
    /// Most recent signal, or `None` before the first one.
    pub signal: Option<Signal>,
    /// Number of signals received so far.
    pub count: u32,
}

impl CancelState {
    /// Reports whether a second signal has arrived, which means cleanup should
    /// stop and defer to `mriya recover`.
    #[must_use]
    pub const fn is_repeated(self) -> bool { self.count >= 2 }
}

/// Cloneable read side of the cancellation channel.
#[derive(Clone, Debug, Default)]
pub struct Cancellation {
    /// Channel receiver; `None` produces a cancellation that never fires.
    receiver: Option<watch::Receiver<CancelState>>,
    /// Operation scope children register under.
    scope: Option<u64>,
}

impl Cancellation {
    /// Returns a cancellation that never fires, used by callers with no signal
    /// handling, such as library tests.
    #[must_use]
    pub fn never() -> Self { Self::default() }

    /// Returns the most recent state without waiting.
    #[must_use]
    pub fn state(&self) -> CancelState {
        self.receiver
            .as_ref()
            .map_or_else(CancelState::default, |receiver| *receiver.borrow())
    }

    /// Reports whether any signal has arrived.
    #[must_use]
    pub fn is_cancelled(&self) -> bool { self.state().signal.is_some() }

    /// Returns the signal that requested cancellation, if any.
    #[must_use]
    pub fn signal(&self) -> Option<Signal> { self.state().signal }

    /// Returns the operation scope this cancellation controls.
    ///
    /// A streaming runner registers its children under this scope, so a sweep
    /// for one operation leaves another operation's children alone.
    #[must_use]
    pub const fn scope(&self) -> Option<u64> {
        // `never()` has no channel, so it has no scope.
        self.scope
    }

    /// Resolves with the first signal, or never resolves when no channel is
    /// attached.
    pub async fn cancelled(&self) -> Signal {
        let Some(receiver) = self.receiver.as_ref() else {
            return pending().await;
        };
        wait_for_signal(receiver.clone()).await
    }

    /// Resolves when a signal arrives after this future starts, or never
    /// resolves when no channel is attached.
    ///
    /// The signal count is captured inside the async body, when the future is
    /// first polled, rather than when it is created. Cleanup starts after the
    /// first signal by definition, so a total count of two cannot mean "stop":
    /// two signals received before cleanup began are still one cancellation.
    /// Only an increase beyond the captured baseline aborts the cleanup that
    /// starts afterwards.
    pub async fn repeated(&self) {
        let Some(receiver) = self.receiver.as_ref() else {
            pending::<()>().await;
            return;
        };
        let mut waiting = receiver.clone();
        let baseline = waiting.borrow().count;
        if waiting
            .wait_for(|state| state.count > baseline)
            .await
            .is_err()
        {
            pending::<()>().await;
        }
    }
}

/// Waits for the first signal published on `receiver`.
///
/// A dropped sender means no further signal can arrive, so the wait becomes a
/// future that never resolves rather than an error the caller must handle.
async fn wait_for_signal(mut receiver: watch::Receiver<CancelState>) -> Signal {
    loop {
        let Ok(state) = receiver.wait_for(|state| state.signal.is_some()).await else {
            return pending().await;
        };
        if let Some(signal) = state.signal {
            return signal;
        }
    }
}

/// Write side of the cancellation channel.
#[derive(Clone, Debug)]
pub struct CancelHandle {
    /// Channel sender.
    sender: watch::Sender<CancelState>,
    /// Operation scope children register under.
    scope: u64,
}

impl CancelHandle {
    /// Creates a channel and its initial read side.
    #[must_use]
    pub fn channel() -> (Self, Cancellation) {
        let (sender, receiver) = watch::channel(CancelState::default());
        let scope = NEXT_SCOPE.fetch_add(1, Ordering::Relaxed);
        (
            Self { sender, scope },
            Cancellation {
                receiver: Some(receiver),
                scope: Some(scope),
            },
        )
    }

    /// Returns another read side of this channel.
    #[must_use]
    pub fn cancellation(&self) -> Cancellation {
        Cancellation {
            receiver: Some(self.sender.subscribe()),
            scope: Some(self.scope),
        }
    }

    /// Records a signal, notifying every reader.
    ///
    /// The active streaming child is killed here rather than by each
    /// orchestrator, so a signal terminates the remote command even while the
    /// blocking SSH call owns the worker thread.
    pub fn cancel(&self, signal: Signal) {
        self.sender.send_modify(|state| {
            state.signal = Some(signal);
            state.count = state.count.saturating_add(1);
        });
        kill_active_children(Some(self.scope));
    }

    /// Installs SIGINT and SIGTERM handlers that cancel this channel.
    ///
    /// # Errors
    ///
    /// Returns the operating-system error when either handler cannot be
    /// installed, and [`std::io::ErrorKind::Unsupported`] on platforms without
    /// Unix signals.
    #[cfg(unix)]
    pub fn install_signal_handlers(&self) -> Result<(), std::io::Error> {
        let mut interrupt =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::interrupt())?;
        let mut terminate =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())?;
        let handle = self.clone();
        tokio::spawn(async move {
            loop {
                let signal = tokio::select! {
                    received = interrupt.recv() => {
                        if received.is_none() {
                            return;
                        }
                        Signal::Interrupt
                    }
                    received = terminate.recv() => {
                        if received.is_none() {
                            return;
                        }
                        Signal::Terminate
                    }
                };
                handle.cancel(signal);
            }
        });
        Ok(())
    }

    /// Installs signal handlers where the platform provides none.
    ///
    /// # Errors
    ///
    /// Always returns [`std::io::ErrorKind::Unsupported`].
    #[cfg(not(unix))]
    pub fn install_signal_handlers(&self) -> Result<(), std::io::Error> {
        Err(std::io::Error::new(
            std::io::ErrorKind::Unsupported,
            "signal handling requires a Unix platform",
        ))
    }
}

/// Resolves `future`, returning `None` when cancellation arrives first.
///
/// The future is dropped when cancellation wins, which is what lets a signal
/// interrupt an awaited provider call between its request and its response.
pub async fn until_cancelled<F, T>(future: F, cancellation: &Cancellation) -> Option<T>
where
    F: Future<Output = T>,
{
    tokio::select! {
        // Check cancellation first: if a signal has already arrived, an
        // immediately ready future must not run its side effect.
        biased;
        _signal = cancellation.cancelled() => None,
        output = future => Some(output),
    }
}

#[cfg(test)]
mod tests {
    //! Unit tests for cancellation state transitions.

    use super::*;

    #[tokio::test]
    async fn a_fresh_channel_is_not_cancelled() {
        let (handle, cancellation) = CancelHandle::channel();
        assert!(!cancellation.is_cancelled());
        drop(handle);
        assert!(!cancellation.is_cancelled());
    }

    #[tokio::test]
    async fn cancelling_publishes_the_signal_and_counts_repeats() {
        let (handle, cancellation) = CancelHandle::channel();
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

        let (handle, cancellation) = CancelHandle::channel();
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

    #[tokio::test(start_paused = true)]
    async fn two_signals_before_cleanup_do_not_abort_the_cleanup_that_starts() {
        let (handle, cancellation) = CancelHandle::channel();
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
        let (_handle, cancellation) = CancelHandle::channel();
        let output = until_cancelled(async { 7 }, &cancellation).await;
        assert_eq!(output, Some(7));
    }

    #[tokio::test]
    async fn until_cancelled_drops_the_future_when_a_signal_arrives() {
        let (handle, cancellation) = CancelHandle::channel();
        let awaited = until_cancelled(std::future::pending::<()>(), &cancellation);
        tokio::spawn(async move {
            tokio::task::yield_now().await;
            handle.cancel(Signal::Interrupt);
        });
        assert_eq!(awaited.await, None);
    }
}
