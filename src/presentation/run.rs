//! Operator-facing wording for run failures and warnings.
//!
//! The run domain returns typed recovery hints and warnings. Rendering lives
//! here so the domain never carries the CLI binary name or the recovery
//! instructions an operator reads.

use std::fmt::{self, Write as _};

use crate::{
    ownership::JournalRef,
    presentation::{cleanup::render_cleanup_failure, ssh_access::render_ssh_access_error},
    run::{ObservedRun, RunCancellation, RunCleanupFailure, RunError, RunWarning},
    sync::RemoteCommandOutput,
};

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
/// use mriya::{ownership::JournalRef, presentation::run::render_kept_journal};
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
/// use mriya::presentation::run::render_interrupted_cleanup;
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
/// use mriya::presentation::run::render_unknown_outcome_recovery;
///
/// assert!(render_unknown_outcome_recovery().contains("mriya recover"));
/// ```
#[must_use]
pub fn render_unknown_outcome_recovery() -> String {
    String::from("run `mriya recover` to reconcile it")
}

/// Renders one run failure for the operator.
///
/// The domain error carries the failure facts, while this renderer adds the
/// operator wording a teardown failure needs: the preserved remote status and
/// the non-fatal notes gathered before teardown stopped. Every other variant
/// already owns its display text.
///
/// # Parameters
///
/// - `error`: the run failure to render.
///
/// # Returns
///
/// The operator-facing failure sentence.
///
/// # Examples
///
/// ```
/// use std::io;
///
/// use mriya::{RunError, presentation::run::render_run_error};
///
/// let error: RunError<io::Error> = RunError::Provision(io::Error::other("no quota"));
/// assert_eq!(
///     render_run_error(&error),
///     "failed to create instance: no quota"
/// );
/// ```
#[must_use]
pub fn render_run_error<BackendError>(error: &RunError<BackendError>) -> String
where
    BackendError: std::error::Error + 'static,
{
    match error {
        RunError::Teardown {
            completed,
            source,
            warnings,
        } => format!(
            "failed to destroy instance: {source}{status}{notes}",
            status = teardown_status_note(completed.as_deref()),
            notes = teardown_warnings_note(warnings),
        ),
        RunError::SshAccess { error: cause } => render_ssh_access_error(cause),
        other => other.to_string(),
    }
}

/// Describes the status a completed workload reported.
///
/// A teardown failure after a completed workload keeps the status visible even
/// though the CLI exits 1. An absent status uses the same wording as
/// `CliError::MissingExitCode`, so the two paths cannot describe the same
/// condition differently.
#[must_use]
fn teardown_status_note(completed: Option<&ObservedRun>) -> String {
    completed.map_or_else(String::new, |run| {
        run.output.exit_code.map_or_else(
            || String::from(" (remote command terminated without an exit status)"),
            |code| format!(" (remote command exited with status {code})"),
        )
    })
}

/// Renders the non-fatal notes gathered before teardown failed.
///
/// The notes are appended rather than dropped so a cache volume that could not
/// be unmounted, or a journal that could not be removed, still reaches the
/// operator beside the teardown failure.
#[must_use]
fn teardown_warnings_note(warnings: &[RunWarning]) -> String {
    let mut notes = String::new();
    for warning in warnings {
        let _written = write!(notes, "; note: {warning}");
    }
    notes
}

/// Describes the cleanup part of a cleanup failure.
fn cleanup_message<BackendError>(failure: &RunCleanupFailure<BackendError>) -> String
where
    BackendError: std::error::Error + 'static,
{
    if failure.interrupted {
        return render_interrupted_cleanup();
    }
    if let Some(error) = failure.cleanup.as_ref() {
        return render_cleanup_failure(error);
    }
    if failure.cleanup_verified {
        return String::from("cleanup verified every postcondition");
    }
    String::from("cleanup did not complete")
}

/// Describes the remote command's status, when one ran.
fn output_message(output: Option<&RemoteCommandOutput>) -> Option<String> {
    output.map(|command_output| {
        command_output.exit_code.map_or_else(
            || String::from("remote command terminated without an exit status"),
            |code| format!("remote command exited with status {code}"),
        )
    })
}

impl<BackendError> fmt::Display for RunCleanupFailure<BackendError>
where
    BackendError: std::error::Error + 'static,
{
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut parts = Vec::new();
        if let (true, Some(primary)) = (self.cleanup_verified, self.primary.as_deref()) {
            parts.push(primary.to_string());
            parts.push(cleanup_message(self));
        } else {
            parts.push(cleanup_message(self));
            if let Some(primary) = self.primary.as_deref() {
                parts.push(format!("after: {primary}"));
            }
        }
        if let Some(output) = output_message(self.output.as_ref()) {
            parts.push(output);
        }
        // The hint holds the reference, not a sentence: render the replay
        // instruction here so a kept journal always tells the operator how to
        // finish the cleanup, in the same words as a cancellation.
        if let Some(crate::ownership::RecoveryHint::JournalKept { reference }) =
            self.recovery.as_ref()
        {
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
        if let Some(crate::ownership::RecoveryHint::JournalKept { reference }) =
            self.recovery.as_ref()
        {
            write!(formatter, "; {}", render_kept_journal(reference))?;
        }
        for warning in &self.warnings {
            write!(formatter, "; note: {warning}")?;
        }
        Ok(())
    }
}

/// Renders one typed run warning.
fn render_run_warning(warning: &RunWarning) -> String {
    match warning {
        RunWarning::UnknownOutcome {
            journal: Some(reference),
            ..
        } => format!(
            concat!(
                "an allocation outcome is unknown; kept the recovery journal at {reference}; ",
                "{recovery}"
            ),
            reference = reference,
            recovery = render_unknown_outcome_recovery()
        ),
        RunWarning::UnknownOutcome { tag, journal: None } => format!(
            "an allocation outcome is unknown; no recovery journal exists for allocation {tag}"
        ),
        RunWarning::JournalRemovalFailed { message } => {
            format!("could not remove the recovery journal: {message}")
        }
        RunWarning::Preserved { resource } => {
            format!("preserved {resource} and left it detached")
        }
        RunWarning::Cleanup(message) | RunWarning::Other(message) => message.clone(),
        RunWarning::CacheRelease { mount_path, detail } => {
            format!("could not release the cache volume at {mount_path}: {detail}")
        }
        RunWarning::StepFailedDuringSignal { message } => {
            format!("a step failed while the signal was handled: {message}")
        }
    }
}

impl fmt::Display for RunWarning {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&render_run_warning(self))
    }
}
