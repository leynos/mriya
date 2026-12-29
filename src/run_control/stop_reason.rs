//! Stop reasons recorded on a [`RunControl`](super::RunControl).

use std::fmt;

/// Why a run stopped before the workload completed.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum StopReason {
    /// The process received `SIGINT`.
    Interrupted,
    /// The process received `SIGTERM`.
    Terminated,
    /// The run's finite time budget expired.
    TimedOut,
}

impl StopReason {
    /// Returns the shell-compatible exit status for this stop reason.
    ///
    /// Interrupted runs use 130, terminated runs 143, and timeouts 124, the
    /// conventional values a shell reports for a command stopped this way.
    ///
    /// # Returns
    ///
    /// The process exit status corresponding to this stop reason.
    #[must_use]
    pub const fn exit_status(self) -> i32 {
        match self {
            Self::Interrupted => 130,
            Self::Terminated => 143,
            Self::TimedOut => 124,
        }
    }

    /// Returns the short label used in infrastructure diagnostics.
    ///
    /// # Returns
    ///
    /// `"SIGINT"`, `"SIGTERM"`, or `"timeout"`.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Interrupted => "SIGINT",
            Self::Terminated => "SIGTERM",
            Self::TimedOut => "timeout",
        }
    }

    /// Returns a human-readable description of the stop.
    ///
    /// # Returns
    ///
    /// The phrase used in operator-facing diagnostics.
    #[must_use]
    pub const fn description(self) -> &'static str {
        match self {
            Self::Interrupted => "interrupted by SIGINT",
            Self::Terminated => "terminated by SIGTERM",
            Self::TimedOut => "run timeout reached",
        }
    }

    /// Returns the numeric encoding used inside the shared atomic.
    ///
    /// # Returns
    ///
    /// A non-zero byte identifying this stop reason.
    pub(super) const fn code(self) -> u8 {
        match self {
            Self::Interrupted => 1,
            Self::Terminated => 2,
            Self::TimedOut => 3,
        }
    }

    /// Decodes a value written by [`StopReason::code`].
    ///
    /// # Parameters
    ///
    /// - `value`: encoded stop reason; zero means no stop has been recorded.
    ///
    /// # Returns
    ///
    /// The decoded reason, or `None` for zero or an unknown encoding.
    pub(super) const fn from_code(value: u8) -> Option<Self> {
        match value {
            1 => Some(Self::Interrupted),
            2 => Some(Self::Terminated),
            3 => Some(Self::TimedOut),
            _ => None,
        }
    }
}

impl fmt::Display for StopReason {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.description())
    }
}
