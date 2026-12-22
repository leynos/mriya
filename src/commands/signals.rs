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
        {
            use tokio::signal::unix::{SignalKind, signal};

            let (Ok(mut interrupt), Ok(mut terminate)) = (
                signal(SignalKind::interrupt()),
                signal(SignalKind::terminate()),
            ) else {
                report_registration_failure();
                return;
            };
            stop_until_second_signal(&mut interrupt, &mut terminate, &shared_flag).await;
        }
        #[cfg(not(unix))]
        {
            if tokio::signal::ctrl_c().await.is_err() {
                report_registration_failure();
                return;
            }
            let mut sequence = StopSequence::default();
            if let StopAction::Exit(code) = sequence.on_signal(&shared_flag, StopSignal::Interrupt)
            {
                std::process::exit(code);
            }
            let _ = tokio::signal::ctrl_c().await;
            std::process::exit(130);
        }
    });
}

/// Cancels on the first stop signal and exits on the second.
///
/// The two streams stay alive across both waits, so a signal that arrives
/// between them is not lost.
#[cfg(unix)]
async fn stop_until_second_signal(
    interrupt: &mut tokio::signal::unix::Signal,
    terminate: &mut tokio::signal::unix::Signal,
    cancellation: &Cancellation,
) {
    let mut sequence = StopSequence::default();
    loop {
        let signal = next_signal(interrupt, terminate).await;
        if let StopAction::Exit(code) = sequence.on_signal(cancellation, signal) {
            std::process::exit(code);
        }
    }
}

/// Waits for either stop signal on Unix.
#[cfg(unix)]
async fn next_signal(
    interrupt: &mut tokio::signal::unix::Signal,
    terminate: &mut tokio::signal::unix::Signal,
) -> StopSignal {
    tokio::select! {
        _ = interrupt.recv() => StopSignal::Interrupt,
        _ = terminate.recv() => StopSignal::Terminate,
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

    use super::{StopAction, StopSequence, StopSignal};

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
}
