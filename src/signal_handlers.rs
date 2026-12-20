//! Installation of process-signal handlers for the CLI.
//!
//! The signal adapter belongs to the binary crate: Unix signals drive the
//! domain [`mriya::cancel::Signal`], while platforms without them report that
//! signal handling is unavailable so the CLI can warn and continue.

use mriya::CancelHandle;
#[cfg(unix)]
use mriya::cancel::Signal;

/// Installs SIGINT and SIGTERM handlers that cancel `handle`.
///
/// # Errors
///
/// Returns the operating-system error when either handler cannot be
/// installed, and [`std::io::ErrorKind::Unsupported`] on platforms without
/// Unix signals.
#[cfg(unix)]
pub(crate) fn install_signal_handlers(handle: &CancelHandle) -> Result<(), std::io::Error> {
    let mut interrupt = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::interrupt())?;
    let mut terminate = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())?;
    let owned_handle = handle.clone();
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
            owned_handle.cancel(signal);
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
pub(crate) fn install_signal_handlers(_handle: &CancelHandle) -> Result<(), std::io::Error> {
    Err(std::io::Error::new(
        std::io::ErrorKind::Unsupported,
        "signal handling requires a Unix platform",
    ))
}
