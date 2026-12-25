//! Wall-clock reads behind an injectable interface.
//!
//! Run timestamps and declared lifetimes both come from the wall clock. Keeping
//! both behind [`Clock`] lets a test supply a fixed instant and assert the
//! exact value a manifest or a deadline carries rather than only its presence.

use std::time::{SystemTime, UNIX_EPOCH};

use thiserror::Error;

use super::writer::system_now_rfc3339;

/// Why a wall-clock read could not be expressed as Unix seconds.
#[derive(Clone, Debug, Eq, PartialEq, Error)]
#[error("the system clock is unavailable: {0}")]
pub struct ClockError(String);

impl ClockError {
    /// Creates a clock failure with `message` as its cause.
    #[must_use]
    pub fn new(message: impl Into<String>) -> Self { Self(message.into()) }
}

/// Supplies the wall-clock values a manifest and a lifetime bound record.
///
/// Recording through a supplied clock lets a test assert the exact value a
/// manifest or a deadline carries, rather than only that a timestamp is
/// present.
pub trait Clock: Send + Sync {
    /// Returns the current time in RFC 3339.
    fn now_rfc3339(&self) -> String;

    /// Returns the monotonic instant the wall clock currently reads.
    ///
    /// A default implementation reads [`std::time::Instant::now`]. A clock
    /// that also fixes the monotonic reading can override this, so a deadline
    /// computed from a fixed wall time is deterministic as well.
    fn now_instant(&self) -> std::time::Instant { std::time::Instant::now() }

    /// Returns the current time in whole seconds since the Unix epoch.
    ///
    /// # Examples
    ///
    /// ```
    /// use mriya::provenance::{Clock, SystemClock};
    ///
    /// let seconds = SystemClock
    ///     .now_unix_seconds()
    ///     .expect("the clock is readable");
    /// assert!(seconds > 0);
    /// ```
    ///
    /// # Errors
    ///
    /// Returns [`ClockError`] when the clock cannot supply a valid time, such
    /// as a system clock that predates the Unix epoch.
    fn now_unix_seconds(&self) -> Result<u64, ClockError>;
}

/// The real system clock.
#[derive(Clone, Copy, Debug, Default)]
pub struct SystemClock;

impl Clock for SystemClock {
    fn now_rfc3339(&self) -> String { system_now_rfc3339() }

    fn now_unix_seconds(&self) -> Result<u64, ClockError> {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|duration| duration.as_secs())
            .map_err(|err| ClockError::new(err.to_string()))
    }
}

/// The process-wide system clock, usable where a `'static` source is needed.
pub static SYSTEM_CLOCK: SystemClock = SystemClock;
