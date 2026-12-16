//! Signal-driven cancellation results for the run workflow.
//!
//! The result carries typed data rather than instructions. A cancellation
//! keeps a [`RecoveryHint`] when a journal survives, and the adapter that
//! prints the result renders the hint into the wording an operator reads.

use std::fmt;

use super::error::{RunCleanupFailure, render_kept_journal};
use crate::{cancel::Signal, ownership::RecoveryHint};

/// Result of a signal-driven cancellation.
#[derive(Debug)]
pub struct RunCancellation<BackendError>
where
    BackendError: std::error::Error + 'static,
{
    /// Signal that requested cancellation.
    pub signal: Signal,
    /// Cleanup outcome, absent when cleanup completed.
    pub cleanup: Option<Box<RunCleanupFailure<BackendError>>>,
    /// Typed reason recovery is needed, when a journal remains to replay.
    pub recovery: Option<RecoveryHint>,
    /// Non-fatal notes gathered before and during cleanup.
    pub warnings: Vec<String>,
}

impl<BackendError> fmt::Display for RunCancellation<BackendError>
where
    BackendError: std::error::Error + 'static,
{
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let state = if self.cleanup.is_some() {
            "ownership-aware cleanup did not complete"
        } else {
            "provisioned resources were cleaned up"
        };
        write!(formatter, "{} received; {state}", self.signal.as_str())?;
        if let Some(cleanup) = self.cleanup.as_deref() {
            write!(formatter, ": {cleanup}")?;
        }
        // The hint holds data, not a sentence: this renderer is the one place
        // the operator-facing wording is produced, so the library `Display`
        // and the CLI print the same text.
        if let Some(RecoveryHint::JournalKept { reference }) = &self.recovery {
            write!(formatter, "; {}", render_kept_journal(reference))?;
        }
        for warning in &self.warnings {
            write!(formatter, "; note: {warning}")?;
        }
        Ok(())
    }
}

impl<BackendError> std::error::Error for RunCancellation<BackendError>
where
    BackendError: std::error::Error + 'static,
{
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        self.cleanup
            .as_deref()
            .map(|cleanup| cleanup as &(dyn std::error::Error + 'static))
    }
}

#[cfg(test)]
mod tests {
    //! Rendering and error-source behaviour of a cancellation result.

    use super::*;
    use crate::{ownership::JournalRef, run::error::RunCleanupFailure};

    /// A cancellation whose cleanup verified every postcondition.
    fn clean() -> RunCancellation<std::io::Error> {
        RunCancellation {
            signal: Signal::Interrupt,
            cleanup: None,
            recovery: None,
            warnings: Vec::new(),
        }
    }

    /// A cleanup failure carrying an interrupted cleanup.
    fn failed_cleanup() -> RunCleanupFailure<std::io::Error> {
        RunCleanupFailure {
            primary: None,
            output: None,
            cleanup: None,
            cleanup_verified: false,
            recovery: None,
            interrupted: true,
            signal: Some(Signal::Interrupt),
            warnings: Vec::new(),
        }
    }

    #[test]
    fn a_clean_cancellation_names_the_signal_and_cleanup() {
        let rendered = clean().to_string();

        assert!(rendered.starts_with("SIGINT received"), "{rendered}");
        assert!(
            rendered.contains("provisioned resources were cleaned up"),
            "{rendered}"
        );
    }

    #[test]
    fn a_failed_cancellation_renders_cleanup_journal_and_warnings() {
        let mut cancelled = clean();
        cancelled.cleanup = Some(Box::new(failed_cleanup()));
        cancelled.recovery = Some(RecoveryHint::journal_kept(
            JournalRef::parse("/tmp/journal.json").expect("the test reference is non-blank"),
        ));
        cancelled
            .warnings
            .push(String::from("cache release failed"));

        let rendered = cancelled.to_string();

        assert!(
            rendered.contains("ownership-aware cleanup did not complete"),
            "{rendered}"
        );
        assert!(rendered.contains("/tmp/journal.json"), "{rendered}");
        assert!(rendered.contains("mriya recover"), "{rendered}");
        assert!(rendered.contains("cache release failed"), "{rendered}");
    }

    #[test]
    fn the_source_is_the_cleanup_failure() {
        let mut cancelled = clean();
        assert!(
            std::error::Error::source(&cancelled).is_none(),
            "a clean cancellation has no source"
        );

        cancelled.cleanup = Some(Box::new(failed_cleanup()));
        assert!(
            std::error::Error::source(&cancelled).is_some(),
            "the cleanup failure is the source"
        );
    }
}
