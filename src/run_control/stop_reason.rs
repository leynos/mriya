//! Stop reasons recorded on a [`RunControl`](super::RunControl).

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
