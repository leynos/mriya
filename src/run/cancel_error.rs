//! Signal-driven cancellation results for the run workflow.

use std::fmt;

use camino::Utf8PathBuf;

use super::error::RunCleanupFailure;
use crate::cancel::Signal;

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
    /// Journal that `mriya recover` can replay, when one remains.
    pub journal: Option<Utf8PathBuf>,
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
        if let Some(journal) = self.journal.as_ref() {
            write!(
                formatter,
                "; run `mriya recover` to finish cleanup recorded in {journal}"
            )?;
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
    use crate::run::error::RunCleanupFailure;

    /// A cancellation whose cleanup verified every postcondition.
    fn clean() -> RunCancellation<std::io::Error> {
        RunCancellation {
            signal: Signal::Interrupt,
            cleanup: None,
            journal: None,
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
            journal: None,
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
        cancelled.journal = Some(Utf8PathBuf::from("/tmp/journal.json"));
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
