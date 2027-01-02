//! Operator-facing wording for init recovery reasons, notes, and warnings.
//!
//! The init domain returns typed [`InitRecovery`], [`InitNote`],
//! [`InitWarning`], and [`InitCancellation`] values. Rendering lives here so
//! the domain never carries the CLI binary name, configuration key, or
//! environment variable names.

use std::fmt::{self, Write as _};

use crate::{
    init::{InitCancelState, InitCancellation, InitNote, InitRecovery, InitWarning},
    presentation::ssh_access::render_ssh_access_error,
};

mod recovery;

use recovery::location;
pub use recovery::render_init_recovery;

/// Renders an init failure for the operator.
///
/// The init domain error owns its display text except for the SSH access
/// variant, whose operator remedies live in the presentation layer.
///
/// # Parameters
///
/// - `error`: the init failure to render.
///
/// # Returns
///
/// The operator-facing failure sentence.
///
/// # Examples
///
/// ```
/// use mriya::{
///     presentation::init::render_init_error,
///     ssh_access::{SshAccessError, SshAccessRefusal},
/// };
///
/// let error: mriya::InitError<std::io::Error> = mriya::InitError::SshAccess {
///     error: SshAccessError::Refused(SshAccessRefusal::NoProjectKeys),
/// };
/// assert!(render_init_error(&error).contains("MRIYA_SYNC_SSH_ACCESS=ephemeral"));
/// ```
#[must_use]
pub fn render_init_error<BackendError>(error: &crate::InitError<BackendError>) -> String
where
    BackendError: std::error::Error + 'static,
{
    match error {
        crate::InitError::SshAccess { error: cause } => render_ssh_access_error(cause),
        other => other.to_string(),
    }
}

/// Configuration key that holds the cache volume identifier.
pub const VOLUME_KEY: &str = "default_volume_id";
/// Environment variable that overrides the cache volume identifier.
pub const VOLUME_ENV_VAR: &str = "SCW_DEFAULT_VOLUME_ID";

/// Renders a typed init warning.
fn render_init_warning(warning: &InitWarning) -> String {
    match warning {
        InitWarning::Recovery(recovery) => render_init_recovery(recovery),
        InitWarning::Cleanup(message) => message.clone(),
        InitWarning::OutcomeUnknownKept { journal } => format!(
            "an allocation outcome is unknown; kept the recovery journal{note}",
            note = location(journal.as_ref())
        ),
        InitWarning::JournalRemovalFailed { journal, message } => format!(
            "could not remove the recovery journal{note}: {message}",
            note = location(journal.as_ref())
        ),
    }
}

/// Renders warnings as `; note: ...` suffixes.
fn notes_suffix(warnings: &[InitWarning]) -> String {
    let mut suffix = String::new();
    for warning in warnings {
        write!(suffix, "; note: {warning}").ok();
    }
    suffix
}

/// Renders a residue recovery reason as a `; ...` suffix.
fn residue_suffix(residue: Option<&InitRecovery>) -> String {
    residue.map_or_else(String::new, |recovery| {
        format!("; {}", render_init_recovery(recovery))
    })
}

/// Renders the `RetainedFormatted` recovery sentence for a volume.
fn retained_formatted(volume_id: &str) -> String {
    render_init_recovery(&InitRecovery::RetainedFormatted {
        volume_id: volume_id.to_owned(),
    })
}

/// Renders an unrecorded-retention note.
fn render_unrecorded_retention(
    volume_id: &str,
    journal_still_records_owned: Option<&crate::ownership::JournalRef>,
    warnings: &[InitWarning],
) -> String {
    let retained = retained_formatted(volume_id);
    let state = journal_still_records_owned.map_or_else(
        || render_init_recovery(&InitRecovery::JournalRemovedForRetention),
        |journal| {
            render_init_recovery(&InitRecovery::JournalStillRecordsOwned {
                journal: Some(journal.clone()),
            })
        },
    );
    format!(
        "{retained}; {state}{warnings}",
        warnings = notes_suffix(warnings)
    )
}

/// Renders an incomplete-cleanup note.
fn render_incomplete_cleanup(
    volume_id: &str,
    failure: Option<&crate::cleanup::CleanupFailure>,
    journal_persisted: bool,
    journal: Option<&crate::ownership::JournalRef>,
) -> String {
    let retained = retained_formatted(volume_id);
    let cleanup_note = failure.map_or_else(
        || {
            render_init_recovery(&InitRecovery::CleanupInterrupted {
                retained_volume: None,
                journal: None,
            })
        },
        |cleanup_failure| format!("cleanup also failed: {cleanup_failure}"),
    );
    let (journal_state, helper_note) = if journal_persisted {
        (
            String::from("the journal now records the volume as retained"),
            format!(
                "; {}",
                render_init_recovery(&InitRecovery::JournalKeptForUnresolvedHelpers {
                    journal: journal.cloned(),
                })
            ),
        )
    } else {
        (
            render_init_recovery(&InitRecovery::JournalKeptStillRecordsOwned {
                journal: journal.cloned(),
            }),
            String::new(),
        )
    };
    format!("{retained}; {cleanup_note}; {journal_state}{helper_note}")
}

/// Renders a typed init note.
fn render_init_note(note: &InitNote) -> String {
    match note {
        InitNote::Recovery(recovery) => render_init_recovery(recovery),
        InitNote::RetainedCleanupUnverified { volume_id, failure } => format!(
            "{retained}; cleanup could not verify it: {failure}",
            retained = retained_formatted(volume_id)
        ),
        InitNote::AllocationCleanedUp { residue, warnings } => format!(
            "the allocation was cleaned up{residue}{warnings}",
            residue = residue_suffix(residue.as_ref()),
            warnings = notes_suffix(warnings)
        ),
        InitNote::AllocationMayRemain { failure } => {
            format!("cleanup failed and the allocation may remain: {failure}")
        }
        InitNote::VolumeDeleted {
            volume_id,
            zone,
            residue,
            warnings,
        } => format!(
            "the new volume {volume_id} in zone {zone} was deleted{residue}{warnings}",
            residue = residue_suffix(residue.as_ref()),
            warnings = notes_suffix(warnings)
        ),
        InitNote::VolumeRetained {
            volume_id,
            residue,
            warnings,
        } => format!(
            "{retained}{residue}{warnings}",
            retained = retained_formatted(volume_id),
            residue = residue_suffix(residue.as_ref()),
            warnings = notes_suffix(warnings)
        ),
        InitNote::VolumeMayRemain {
            volume_id,
            zone,
            failure,
        } => format!(
            "cleanup failed, so the new volume {volume_id} in zone {zone} may remain: {failure}"
        ),
        InitNote::UnrecordedRetention {
            volume_id,
            journal_still_records_owned,
            warnings,
        } => render_unrecorded_retention(volume_id, journal_still_records_owned.as_ref(), warnings),
        InitNote::IncompleteCleanup {
            volume_id,
            failure,
            journal_persisted,
            journal,
        } => render_incomplete_cleanup(
            volume_id,
            failure.as_ref(),
            *journal_persisted,
            journal.as_ref(),
        ),
    }
}

/// Renders a cancellation state clause.
fn render_cancel_state(state: &InitCancelState) -> String {
    match state {
        InitCancelState::CleanedUp {
            journal_kept: false,
        } => String::from("provisioned resources were cleaned up"),
        InitCancelState::CleanedUp { journal_kept: true } => String::from(
            "cleanup verified the provisioned resources, but the recovery journal was kept",
        ),
        InitCancelState::CleanupFailed(failure) => {
            format!("ownership-aware cleanup did not complete: {failure}")
        }
        InitCancelState::Interrupted { journal } => {
            render_init_recovery(&InitRecovery::CleanupInterruptedAfterSweep {
                journal: journal.clone(),
            })
        }
    }
}

/// Renders a typed init cancellation message.
fn render_init_cancellation(cancellation: &InitCancellation) -> String {
    match cancellation {
        InitCancellation::AfterCleanup {
            signal,
            state,
            retained,
            warnings,
        } => format!(
            "{} received; {state}{retained}{warnings}",
            signal.as_str(),
            state = render_cancel_state(state),
            retained = render_init_recovery(retained),
            warnings = notes_suffix(warnings)
        ),
        InitCancellation::RetainedDuringCleanup {
            signal,
            volume_id,
            written,
            recovery,
        } => {
            let written_clause = match written {
                Ok(location) => format!(" and recorded in {}", location.as_str()),
                Err(error) => format!(", but recording it failed: {error}"),
            };
            let recovery_clause = recovery.as_ref().map_or_else(String::new, |reason| {
                format!("; {}", render_init_recovery(reason))
            });
            let retained = format!(
                "{} received during cleanup; the volume {volume_id} is retained",
                signal.as_str()
            );
            format!("{retained}{written_clause}{recovery_clause}")
        }
    }
}

impl fmt::Display for InitWarning {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&render_init_warning(self))
    }
}

impl fmt::Display for InitNote {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&render_init_note(self))
    }
}

impl fmt::Display for InitCancellation {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&render_init_cancellation(self))
    }
}

#[cfg(test)]
mod tests {
    //! Rendering tests for the init recovery wording.

    use super::*;
    use crate::ownership::JournalRef;

    /// The typed reason itself carries no CLI sentence: the renderer owns the
    /// wording, and the same value renders the same operator text.
    #[test]
    fn a_typed_recovery_reason_renders_into_the_operator_note() {
        let reason = InitRecovery::CleanupInterrupted {
            retained_volume: Some(String::from("vol-1")),
            journal: JournalRef::parse("runs/a.json"),
        };

        let rendered = render_init_recovery(&reason);

        assert!(rendered.contains("vol-1"), "{rendered}");
        assert!(rendered.contains("mriya recover"), "{rendered}");
        assert!(rendered.contains("runs/a.json"), "{rendered}");
    }

    /// An interrupted cleanup names the retained volume so the operator can
    /// configure it before replaying the journal.
    #[test]
    fn an_interrupted_cleanup_names_the_retained_volume() {
        let reason = InitRecovery::CleanupInterrupted {
            retained_volume: Some(String::from("vol-1")),
            journal: JournalRef::parse("runs/a.json"),
        };

        let rendered = render_init_recovery(&reason);

        for expected in [
            "interrupted",
            "vol-1",
            VOLUME_KEY,
            VOLUME_ENV_VAR,
            "mriya recover",
            "journal",
        ] {
            assert!(
                rendered.contains(expected),
                "`{expected}` must appear in: {rendered}"
            );
        }

        let without_volume = render_init_recovery(&InitRecovery::CleanupInterrupted {
            retained_volume: None,
            journal: JournalRef::parse("runs/a.json"),
        });
        assert!(
            !without_volume.contains(VOLUME_KEY),
            "no volume instruction belongs in an allocation-free message: {without_volume}"
        );
    }

    /// A retained volume formatted successfully names the configuration key and
    /// the recovery step through the renderer, not through a stored sentence.
    #[test]
    fn a_retained_formatted_volume_renders_its_instructions() {
        let rendered = render_init_recovery(&InitRecovery::RetainedFormatted {
            volume_id: String::from("vol-1"),
        });

        for expected in ["vol-1", VOLUME_KEY, VOLUME_ENV_VAR, "mriya recover"] {
            assert!(rendered.contains(expected), "{rendered}");
        }
    }
}
