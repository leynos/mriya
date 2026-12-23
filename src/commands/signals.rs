//! Operator stop signals for the CLI.
//!
//! Listening for signals and ending the process are process-wide side
//! effects, so they live in the CLI adapter rather than beside the run
//! domain. [`Cancellation`](mriya::Cancellation) remains a plain shared flag
//! that the orchestrator reads between lifecycle steps.

use mriya::Cancellation;

/// A signal that asked the CLI to stop.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum StopSignal {
    /// `Ctrl-C` (`SIGINT`).
    Interrupt,
    /// `SIGTERM`. Only installed on Unix, where the signal stream exists.
    #[cfg(unix)]
    Terminate,
}

impl StopSignal {
    /// Returns the conventional shell exit status for this signal.
    const fn exit_code(self) -> i32 {
        match self {
            Self::Interrupt => 130,
            #[cfg(unix)]
            Self::Terminate => 143,
        }
    }
}

/// What the CLI does in response to one stop signal.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum StopAction {
    /// Cancel the run and keep waiting for a second signal.
    Cancel,
    /// End the process with this status.
    Exit(i32),
}

/// The first-signal-cancels, second-signal-exits decision.
///
/// Kept separate from the signal streams so the policy is testable without
/// sending a real process signal; the streams and `std::process::exit` remain
/// process-wide side effects in [`install_signal_stop`].
#[derive(Debug, Default)]
pub(crate) struct StopSequence {
    /// Whether a first signal has already cancelled the run.
    cancelled: bool,
}

impl StopSequence {
    /// Applies `signal` to `cancellation` and reports the next action.
    ///
    /// A second signal ends the process immediately, because a step blocked in
    /// the parent process cannot observe the cancellation flag.
    #[must_use]
    pub(crate) fn on_signal(
        &mut self,
        cancellation: &Cancellation,
        signal: StopSignal,
    ) -> StopAction {
        if self.cancelled {
            return StopAction::Exit(signal.exit_code());
        }
        self.cancelled = true;
        cancellation.cancel();
        StopAction::Cancel
    }
}

/// Installs `Ctrl-C` and `SIGTERM` handling that cancels `cancellation`.
///
/// The first signal asks the run to stop at its next lifecycle boundary. A
/// second signal ends the process immediately, because a step blocked in the
/// parent process cannot observe the flag. A registration failure is reported
/// to standard error and otherwise leaves the run unaffected.
pub(crate) fn install_signal_stop(cancellation: &Cancellation) {
    let shared_flag = cancellation.clone();
    tokio::spawn(async move {
        #[cfg(unix)]
        let mut listener = {
            use tokio::signal::unix::{SignalKind, signal};

            let (Ok(interrupt), Ok(terminate)) = (
                signal(SignalKind::interrupt()),
                signal(SignalKind::terminate()),
            ) else {
                report_registration_failure();
                return;
            };
            UnixStopSignals {
                interrupt,
                terminate,
            }
        };
        // One listener serves both waits, so a `Ctrl-C` between them stays
        // queued instead of being lost by a fresh registration.
        #[cfg(not(unix))]
        let mut listener = {
            let Ok(listener) = tokio::signal::windows::ctrl_c() else {
                report_registration_failure();
                return;
            };
            WindowsStopSignals { listener }
        };
        let code = stop_until_exit(&mut listener, &shared_flag).await;
        std::process::exit(code);
    });
}

/// A source that keeps delivering stop signals across waits.
trait StopSignals {
    /// Waits for the next stop signal, or `None` when the source closes.
    fn next_signal(&mut self) -> impl std::future::Future<Output = Option<StopSignal>> + Send;
}

/// The Unix signal streams for `Ctrl-C` and `SIGTERM`.
#[cfg(unix)]
struct UnixStopSignals {
    /// The `SIGINT` stream.
    interrupt: tokio::signal::unix::Signal,
    /// The `SIGTERM` stream.
    terminate: tokio::signal::unix::Signal,
}

#[cfg(unix)]
impl StopSignals for UnixStopSignals {
    #[expect(
        clippy::manual_async_fn,
        reason = "the trait implementation must keep the future `Send`"
    )]
    fn next_signal(&mut self) -> impl std::future::Future<Output = Option<StopSignal>> + Send {
        async move {
            tokio::select! {
                _ = self.interrupt.recv() => Some(StopSignal::Interrupt),
                _ = self.terminate.recv() => Some(StopSignal::Terminate),
            }
        }
    }
}

/// The Windows `Ctrl-C` listener held open for the life of the run.
#[cfg(not(unix))]
struct WindowsStopSignals {
    /// The one `Ctrl-C` listener created for this run.
    listener: tokio::signal::windows::CtrlC,
}

#[cfg(not(unix))]
impl StopSignals for WindowsStopSignals {
    #[expect(
        clippy::manual_async_fn,
        reason = "the trait implementation must keep the future `Send`"
    )]
    fn next_signal(&mut self) -> impl std::future::Future<Output = Option<StopSignal>> + Send {
        async move { self.listener.recv().await.map(|()| StopSignal::Interrupt) }
    }
}

/// Cancels on the first stop signal and returns the exit code for the second.
///
/// The source stays alive across both waits, so a signal that arrives between
/// them is not lost. A closed source ends the wait with the interrupt code:
/// the run is already cancelled and no further signal can be delivered.
async fn stop_until_exit<S: StopSignals>(signals: &mut S, cancellation: &Cancellation) -> i32 {
    let mut sequence = StopSequence::default();
    loop {
        let Some(signal) = signals.next_signal().await else {
            return StopSignal::Interrupt.exit_code();
        };
        if let StopAction::Exit(code) = sequence.on_signal(cancellation, signal) {
            return code;
        }
    }
}

/// Reports that the operating system refused a signal registration.
fn report_registration_failure() {
    use std::io::Write as _;

    drop(writeln!(
        std::io::stderr(),
        "mriya: could not install the interrupt handler; Ctrl-C will not stop the run"
    ));
}

#[cfg(test)]
mod tests {
    //! The first-signal-cancels, second-signal-exits policy.

    use mriya::Cancellation;

    use super::{StopAction, StopSequence, StopSignal, StopSignals, stop_until_exit};

    #[test]
    fn the_first_signal_cancels_the_run() {
        let cancellation = Cancellation::new();
        let mut sequence = StopSequence::default();

        let action = sequence.on_signal(&cancellation, StopSignal::Interrupt);

        assert_eq!(action, StopAction::Cancel);
        assert!(cancellation.is_cancelled());
    }

    #[test]
    fn the_second_signal_selects_the_signal_exit_code() {
        let cases = [
            (StopSignal::Interrupt, 130),
            #[cfg(unix)]
            (StopSignal::Terminate, 143),
        ];
        for (signal, code) in cases {
            let cancellation = Cancellation::new();
            let mut sequence = StopSequence::default();
            assert_eq!(
                sequence.on_signal(&cancellation, StopSignal::Interrupt),
                StopAction::Cancel
            );

            assert_eq!(
                sequence.on_signal(&cancellation, signal),
                StopAction::Exit(code)
            );
        }
    }

    /// A source that delivers a fixed list of signals and then closes.
    struct ScriptedSignals {
        /// Signals still to deliver.
        remaining: std::collections::VecDeque<StopSignal>,
        /// Identifies this source, so a test can prove one source served both
        /// waits rather than a fresh listener replacing it.
        id: usize,
        /// IDs of the sources that delivered each observed signal.
        observed_from: Vec<usize>,
    }

    impl ScriptedSignals {
        /// Builds a source delivering `signals` in order.
        fn new(signals: impl IntoIterator<Item = StopSignal>) -> Self {
            Self {
                remaining: signals.into_iter().collect(),
                id: 7,
                observed_from: Vec::new(),
            }
        }
    }

    impl StopSignals for ScriptedSignals {
        #[expect(
            clippy::manual_async_fn,
            reason = "the trait implementation must keep the future `Send`"
        )]
        fn next_signal(&mut self) -> impl std::future::Future<Output = Option<StopSignal>> + Send {
            async move {
                let signal = self.remaining.pop_front();
                self.observed_from
                    .extend(signal.is_some().then_some(self.id));
                signal
            }
        }
    }

    /// One listener serves both waits, so a signal between them is delivered.
    ///
    /// The second signal is queued before the caller polls again, as Ctrl-C
    /// arriving between the cancellation and the second wait would be. A loop
    /// that built a separate listener for the second wait would miss it.
    #[tokio::test]
    async fn a_signal_between_the_two_waits_keeps_one_listener() {
        let cancellation = Cancellation::new();
        let mut source = ScriptedSignals::new([StopSignal::Interrupt, StopSignal::Interrupt]);

        let code = stop_until_exit(&mut source, &cancellation).await;

        assert_eq!(code, 130);
        assert!(cancellation.is_cancelled());
        assert_eq!(
            source.observed_from,
            vec![source.id, source.id],
            "both signals must come from the one listener"
        );
    }

    /// A closed signal source ends the wait after cancellation with 130.
    #[tokio::test]
    async fn a_closed_source_after_cancellation_exits_with_the_interrupt_code() {
        let cancellation = Cancellation::new();
        let mut source = ScriptedSignals::new([StopSignal::Interrupt]);

        let code = stop_until_exit(&mut source, &cancellation).await;

        assert_eq!(code, 130);
        assert!(cancellation.is_cancelled());
    }
}
