//! The local tool-execution port provenance needs.
//!
//! Git inspection and archive extraction run local tools, but the provenance
//! module owns the meaning of their answers. Keeping the seam behind this
//! small port means provenance does not name the sync adapter, and the sync
//! adapter supplies the implementation that maps process errors.

use std::{ffi::OsString, fmt};

/// Captured output from one local tool invocation.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ToolOutput {
    /// Exit status, when the process reported one.
    pub code: Option<i32>,
    /// Captured standard output.
    pub stdout: String,
    /// Captured standard error.
    pub stderr: String,
}

impl ToolOutput {
    /// Reports whether the tool exited successfully.
    #[must_use]
    pub const fn is_success(&self) -> bool { matches!(self.code, Some(0)) }
}

/// Why a local tool invocation did not produce output.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ToolError {
    /// The invocation was stopped at the attempt's declared lifetime.
    DeadlineExceeded {
        /// Program that was stopped.
        program: String,
        /// Optional note describing the stop.
        stop_note: String,
    },
    /// The tool could not start or reported another error.
    Other(String),
}

impl fmt::Display for ToolError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::DeadlineExceeded { program, .. } => {
                write!(formatter, "{program} was stopped at the declared lifetime")
            }
            Self::Other(message) => formatter.write_str(message),
        }
    }
}

impl std::error::Error for ToolError {}

/// Runs a local tool quietly with selected environment variables removed.
pub trait ToolRunner {
    /// Runs `program` with `args`, removing the named environment variables.
    ///
    /// # Errors
    ///
    /// Returns [`ToolError::DeadlineExceeded`] when the call was stopped at
    /// the declared lifetime, or [`ToolError::Other`] for another failure.
    fn run_captured_with_env(
        &self,
        program: &str,
        args: &[OsString],
        removed: &[&str],
    ) -> Result<ToolOutput, ToolError>;
}
