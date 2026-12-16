//! The structured failure reported when ownership-aware cleanup cannot verify
//! its postconditions.
//!
//! The type keeps the primary error, the completed remote output, and the typed
//! cleanup failure together so the CLI can render one message naming all three.
//! Recovery instructions stay typed: the type records *that* a journal remains
//! or *that* a second signal interrupted cleanup, and the rendering helpers
//! below are the one place the operator-facing wording is produced.

use std::fmt;

use super::RunError;
use crate::{
    cancel::Signal,
    cleanup::CleanupFailure,
    ownership::{JournalRef, RecoveryHint},
    sync::RemoteCommandOutput,
};

/// Everything known when cleanup could not verify its postconditions.
#[derive(Debug)]
pub struct RunCleanupFailure<BackendError>
where
    BackendError: std::error::Error + 'static,
{
    /// The failure that triggered cleanup, when there was one.
    pub primary: Option<Box<RunError<BackendError>>>,
    /// Output of a remote command that completed before cleanup ran.
    pub output: Option<RemoteCommandOutput>,
    /// Typed cleanup failure, absent when a second signal interrupted cleanup.
    pub cleanup: Option<CleanupFailure>,
    /// Whether cleanup verified every postcondition.
    ///
    /// A failure that merely carries notes — a signal during cleanup, or a
    /// journal that could not be removed — has verified cleanup, and the
    /// message must not call it incomplete.
    pub cleanup_verified: bool,
    /// Typed reason recovery is needed, when a journal remains to replay.
    ///
    /// The variant carries data rather than wording; the CLI renders it.
    pub recovery: Option<RecoveryHint>,
    /// Whether a second signal stopped cleanup early.
    pub interrupted: bool,
    /// A signal that arrived while cleanup was running.
    pub signal: Option<Signal>,
    /// Non-fatal notes gathered before and during cleanup.
    pub warnings: Vec<String>,
}

impl<BackendError> RunCleanupFailure<BackendError>
where
    BackendError: std::error::Error + 'static,
{
    /// Describes the cleanup part of the failure.
    fn cleanup_message(&self) -> String {
        if self.interrupted {
            return render_interrupted_cleanup();
        }
        if let Some(error) = self.cleanup.as_ref() {
            return format!("cleanup failed: {error}");
        }
        if self.cleanup_verified {
            return String::from("cleanup verified every postcondition");
        }
        String::from("cleanup did not complete")
    }

    /// Describes the remote command's status, when one ran.
    fn output_message(&self) -> Option<String> {
        self.output.as_ref().map(|output| {
            output.exit_code.map_or_else(
                || String::from("remote command terminated without an exit status"),
                |code| format!("remote command exited with status {code}"),
            )
        })
    }
}

impl<BackendError> fmt::Display for RunCleanupFailure<BackendError>
where
    BackendError: std::error::Error + 'static,
{
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut parts = Vec::new();
        if let (true, Some(primary)) = (self.cleanup_verified, self.primary.as_deref()) {
            parts.push(primary.to_string());
            parts.push(self.cleanup_message());
        } else {
            parts.push(self.cleanup_message());
            if let Some(primary) = self.primary.as_deref() {
                parts.push(format!("after: {primary}"));
            }
        }
        if let Some(output) = self.output_message() {
            parts.push(output);
        }
        // The hint holds the reference, not a sentence: render the replay
        // instruction here so a kept journal always tells the operator how to
        // finish the cleanup, in the same words as a cancellation.
        if let Some(RecoveryHint::JournalKept { reference }) = self.recovery.as_ref() {
            parts.push(render_kept_journal(reference));
        }
        if let Some(signal) = self.signal {
            parts.push(format!("{} arrived during cleanup", signal.as_str()));
        }
        formatter.write_str(&parts.join("; "))?;
        for warning in &self.warnings {
            write!(formatter, "; note: {warning}")?;
        }
        Ok(())
    }
}

/// Renders the instruction for a kept recovery journal.
///
/// The wording is unchanged from the message the type used to embed, so an
/// operator's expectations keep working while the type itself carries only the
/// journal reference.
///
/// # Parameters
///
/// - `reference`: the journal the operator must replay.
///
/// # Returns
///
/// One clause naming the replay command and the journal.
///
/// # Examples
///
/// ```
/// use mriya::{ownership::JournalRef, run::render_kept_journal};
///
/// let reference = JournalRef::parse("runs/a.json").expect("non-blank");
/// assert!(
///     render_kept_journal(&reference)
///         .contains("run `mriya recover` to finish cleanup recorded in runs/a.json"),
/// );
/// ```
#[must_use]
pub fn render_kept_journal(reference: &JournalRef) -> String {
    format!("run `mriya recover` to finish cleanup recorded in {reference}")
}

/// Renders the clause for a cleanup a second signal interrupted.
///
/// # Returns
///
/// The clause naming the replay command that finishes the interrupted cleanup.
///
/// # Examples
///
/// ```
/// use mriya::run::render_interrupted_cleanup;
///
/// assert!(
///     render_interrupted_cleanup().contains(
///         "cleanup was interrupted by a second signal; run `mriya recover` to finish it"
///     ),
/// );
/// ```
#[must_use]
pub fn render_interrupted_cleanup() -> String {
    String::from("cleanup was interrupted by a second signal; run `mriya recover` to finish it")
}

/// Renders the clause for a journal whose allocation outcome is unknown.
///
/// The surrounding note already names the journal, so this clause carries the
/// instruction alone.
///
/// # Returns
///
/// The clause naming the replay command that reconciles the journal.
///
/// # Examples
///
/// ```
/// use mriya::run::render_unknown_outcome_recovery;
///
/// assert!(render_unknown_outcome_recovery().contains("mriya recover"));
/// ```
#[must_use]
pub fn render_unknown_outcome_recovery() -> String {
    String::from("run `mriya recover` to reconcile it")
}

impl<BackendError> std::error::Error for RunCleanupFailure<BackendError>
where
    BackendError: std::error::Error + 'static,
{
    /// Returns the typed cleanup error first, or the primary failure when
    /// cleanup reported no typed error.
    ///
    /// A cleanup that verified every postcondition but still carries notes
    /// has no cleanup error to hand back, yet its primary failure is the
    /// reason the run stopped and must stay reachable through the source
    /// chain rather than only through `Display`.
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        self.cleanup
            .as_ref()
            .map(|error| error as &(dyn std::error::Error + 'static))
            .or_else(|| {
                self.primary
                    .as_deref()
                    .map(|error| error as &(dyn std::error::Error + 'static))
            })
    }
}
