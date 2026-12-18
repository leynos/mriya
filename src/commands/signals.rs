//! Operator stop signals for the CLI.
//!
//! Listening for signals and ending the process are process-wide side
//! effects, so they live in the CLI adapter rather than beside the run
//! domain. [`Cancellation`](mriya::Cancellation) remains a plain shared flag
//! that the orchestrator reads between lifecycle steps.

use mriya::Cancellation;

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
            // The streams stay alive across both waits, so a signal that
            // arrives between them is not lost.
            tokio::select! {
                _ = interrupt.recv() => {}
                _ = terminate.recv() => {}
            }
            shared_flag.cancel();
            let code = tokio::select! {
                _ = interrupt.recv() => 130,
                _ = terminate.recv() => 143,
            };
            std::process::exit(code);
        }
        #[cfg(not(unix))]
        {
            if tokio::signal::ctrl_c().await.is_err() {
                report_registration_failure();
                return;
            }
            shared_flag.cancel();
            let _ = tokio::signal::ctrl_c().await;
            std::process::exit(130);
        }
    });
}

/// Reports that the operating system refused a signal registration.
fn report_registration_failure() {
    use std::io::Write as _;

    drop(writeln!(
        std::io::stderr(),
        "mriya: could not install the interrupt handler; Ctrl-C will not stop the run"
    ));
}
