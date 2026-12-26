//! Single-line operator messages for the recovery command.
//!
//! Every renderer ends its text with a newline so callers can write the
//! returned string without adding formatting of their own.

use camino::Utf8Path;

use super::reasons::{render_kept_reason, render_promotion_warning};
use crate::{
    cancel::Signal,
    cleanup::CleanupFailure,
    ownership::AllocationTag,
    recovery::{PendingJournals, RecoveryEvent},
};

/// Renders the message for a store with no recovery journals.
///
/// # Parameters
///
/// - `root`: journal store directory that was searched.
///
/// # Returns
///
/// The empty-store line, ending with a newline.
#[must_use]
pub fn render_no_journals(root: &Utf8Path) -> String {
    format!("no recovery journals found in {root}\n")
}

/// Renders the message for a journal skipped because another recovery holds it.
///
/// # Parameters
///
/// - `path`: journal path whose claim is held elsewhere.
///
/// # Returns
///
/// The skip line, ending with a newline.
#[must_use]
pub fn render_skipped_claim(path: &Utf8Path) -> String {
    format!("skipping {path}: another recovery holds its claim\n")
}

/// Renders the message for a journal skipped because its owning run is alive.
///
/// # Parameters
///
/// - `path`: journal path whose owning run is still alive.
///
/// # Returns
///
/// The skip line, ending with a newline.
#[must_use]
pub fn render_skipped_live(path: &Utf8Path) -> String {
    format!("skipping {path}: its owning run is still alive\n")
}

/// Renders the diagnostic for an ownerless journal kept without `--force`.
///
/// # Parameters
///
/// - `path`: journal path whose owner could not be identified.
///
/// # Returns
///
/// The diagnostic line, ending with a newline.
#[must_use]
pub fn render_ownerless_diagnostic(path: &Utf8Path) -> String {
    format!(
        "keeping {path}: its owning process could not be identified, so it may belong to a \
         live run; confirm no run owns it and rerun `mriya recover --force`\n"
    )
}

/// Renders the warning line for one recovery warning.
///
/// # Parameters
///
/// - `warning`: warning detail gathered during replay.
///
/// # Returns
///
/// The warning line, ending with a newline.
#[must_use]
pub fn render_recovery_warning(warning: &str) -> String { format!("warning: {warning}\n") }

/// Renders the failure line for a recovery cleanup that did not verify.
///
/// # Parameters
///
/// - `tag`: allocation tag of the replayed journal.
/// - `failure`: causes of the unverified cleanup.
///
/// # Returns
///
/// The failure line, ending with a newline.
#[must_use]
pub fn render_recovery_failed(tag: &AllocationTag, failure: &CleanupFailure) -> String {
    format!("recovery of {tag} failed: {failure}\n")
}

/// Renders the message for an interrupted command before a journal is replayed.
///
/// # Parameters
///
/// - `signal`: signal that requested the stop.
/// - `path`: journal path that was not replayed.
///
/// # Returns
///
/// The interruption line, ending with a newline.
#[must_use]
pub fn render_stopped_before(signal: Signal, path: &Utf8Path) -> String {
    format!(
        "{} received; stopped before replaying {path}\n",
        signal.as_str()
    )
}

/// Renders the message for a journal the command kept.
///
/// # Parameters
///
/// - `path`: journal path that remains in the store.
/// - `reason`: typed reason rendered by the recovery presentation helpers.
///
/// # Returns
///
/// The kept-journal line, ending with a newline.
#[must_use]
pub fn render_journal_kept(path: &Utf8Path, reason: &str) -> String {
    format!("journal kept at {path}: {reason}\n")
}

/// Renders the message for a replay interrupted by a signal.
///
/// # Parameters
///
/// - `signal`: signal that interrupted the replay.
/// - `path`: journal path that remains in the store.
///
/// # Returns
///
/// The interruption line, ending with a newline.
#[must_use]
pub fn render_interrupted_while_replaying(signal: Signal, path: &Utf8Path) -> String {
    format!(
        "{} received while replaying {path}; the journal is kept\n",
        signal.as_str()
    )
}

/// Renders the warning for earlier recovery journals still in the store.
///
/// # Parameters
///
/// - `count`: number of journals left by earlier runs.
/// - `root`: journal store directory that holds them.
///
/// # Returns
///
/// The pending-journal warning line, ending with a newline.
#[must_use]
pub fn render_pending_journals(count: usize, root: &Utf8Path) -> String {
    format!(
        concat!(
            "warning: {} recovery journal(s) from earlier runs remain in {}; ",
            "run `mriya recover` to clean them up\n"
        ),
        count, root
    )
}

/// Renders one recovery event as the operator reads it.
///
/// # Parameters
///
/// - `event`: diagnostic emitted by the recovery workflow.
///
/// # Returns
///
/// The operator line, ending with a newline.
#[must_use]
pub fn render_recovery_event(event: &RecoveryEvent) -> String {
    match event {
        RecoveryEvent::NoJournals { root } => render_no_journals(root),
        RecoveryEvent::SkippedClaim { path } => render_skipped_claim(path),
        RecoveryEvent::SkippedLive { path } => render_skipped_live(path),
        RecoveryEvent::OwnerlessDiagnostic { path } => render_ownerless_diagnostic(path),
        RecoveryEvent::StoppedBefore { signal, path } => render_stopped_before(*signal, path),
        RecoveryEvent::InterruptedWhileReplaying { signal, path } => {
            render_interrupted_while_replaying(*signal, path)
        }
        RecoveryEvent::PromotionWarning(warning) => render_recovery_warning(
            &render_promotion_warning(&warning.volume_id, &warning.error),
        ),
        RecoveryEvent::CleanupFailed { tag, failure } => render_recovery_failed(tag, failure),
        RecoveryEvent::Recovered {
            tag,
            report,
            ledger,
        } => super::render_recovered(tag, report, ledger),
        RecoveryEvent::UnconfiguredVolumes { volumes } => {
            super::render_unconfigured_volumes(volumes)
        }
        RecoveryEvent::JournalKept { path, reason } => {
            render_journal_kept(path, &render_kept_reason(reason))
        }
    }
}

/// Renders the pending-journal notice for `run` and `init`.
///
/// # Parameters
///
/// - `notice`: count and journal root left by earlier runs.
///
/// # Returns
///
/// The warning line, ending with a newline.
#[must_use]
pub fn render_pending_journals_notice(notice: &PendingJournals) -> String {
    render_pending_journals(notice.count, &notice.root)
}

#[cfg(test)]
mod tests {
    //! Rendering tests for the recovery command lines.

    use camino::Utf8Path;

    use super::{render_ownerless_diagnostic, render_pending_journals};

    #[test]
    fn the_ownerless_diagnostic_names_the_journal_and_force_flag() {
        let path = Utf8Path::new("/state/mriya/runs/a.json");

        let diagnostic = render_ownerless_diagnostic(path);

        assert!(diagnostic.contains(path.as_str()), "{diagnostic}");
        assert!(diagnostic.contains("mriya recover --force"), "{diagnostic}");
    }

    #[test]
    fn the_pending_warning_names_the_count_root_and_recovery_command() {
        let root = Utf8Path::new("/state/mriya/runs");

        let warning = render_pending_journals(2, root);

        assert!(warning.contains('2'), "{warning}");
        assert!(warning.contains(root.as_str()), "{warning}");
        assert!(warning.contains("mriya recover"), "{warning}");
    }
}
