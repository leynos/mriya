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

/// Identifier source for operation scopes, unique within the process.
static NEXT_SCOPE: AtomicU64 = AtomicU64::new(1);

/// Terminates the streaming children belonging to one operation scope.
///
/// The cancellation view is deliberately independent of the process registry:
/// an orchestrator supplies the implementation it wants, production wires in
/// [`crate::sync::kill_active_children`], and a test can supply a recorder.
/// `None` names the unscoped runners only, never every runner.
pub type Terminator = fn(Option<u64>);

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
    /// Port that stops the scope's streaming children after a signal.
    terminate: Terminator,
}

impl CancelHandle {
    /// Creates a channel, its initial read side, and the termination port the
    /// write side calls when a signal arrives.
    ///
    /// # Parameters
    ///
    /// - `terminate`: called with this channel's scope after every signal is published, so a
    ///   blocking child is stopped even while the signal listener holds no operation context.
    ///   Production passes [`crate::sync::kill_active_children`]; tests may pass a recorder.
    ///
    /// # Returns
    ///
    /// The write side and one read side of the same channel. The scope is
    /// allocated here and shared by every later
    /// [`CancelHandle::cancellation`].
    #[must_use]
    pub fn channel(terminate: Terminator) -> (Self, Cancellation) {
        let (sender, receiver) = watch::channel(CancelState::default());
        let scope = NEXT_SCOPE.fetch_add(1, Ordering::Relaxed);
        (
            Self {
                sender,
                scope,
                terminate,
            },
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
    /// The injected [`Terminator`] runs after the channel update, so the
    /// active streaming child is stopped even while the blocking SSH call owns
    /// the worker thread, and a reader that wakes first still sees the new
    /// signal state.
    ///
    /// # Parameters
    ///
    /// - `signal`: the signal to publish to every read side.
    pub fn cancel(&self, signal: Signal) {
        self.sender.send_modify(|state| {
            state.signal = Some(signal);
            state.count = state.count.saturating_add(1);
        });
        (self.terminate)(Some(self.scope));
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
///
/// # Parameters
///
/// - `future`: the work to await. It is cancelled, and therefore dropped, when a signal arrives
///   first.
/// - `cancellation`: the read side of the channel that carries the signal.
///
/// # Returns
///
/// `Some(output)` when `future` completes first, or `None` when cancellation
/// arrives first or has already arrived.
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
mod tests;
