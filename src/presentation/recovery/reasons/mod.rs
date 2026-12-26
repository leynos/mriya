//! Operator-facing reason text for recovery and settlement decisions.
//!
//! The recovery engine keeps its decisions typed and stores the rendered
//! reason only as data carried to the command. The engine and settlement
//! reason renderers live in separate modules so each module stays a small,
//! focused set of formatters. This module re-exports both.

use crate::recovery::{KeptReason, OverrideConflict, ResolutionFailure};

mod engine;
mod settlement;

pub use engine::{
    render_claim_failure,
    render_cleanup_unverified_reason,
    render_duplicate_unaccounted_address_resolution_reason,
    render_duplicate_unproven_root_resolution_reason,
    render_fence_failure,
    render_journal_open_failure,
    render_journal_read_failure,
    render_journal_repersist_failure,
    render_ownerless_keep_reason,
    render_unaccounted_address_resolution_failed_reason,
    render_unproven_root_resolution_failed_reason,
};
pub use settlement::{
    render_config_unreadable_reason,
    render_journal_removal_failed_reason,
    render_outcome_resolution_failed_reason,
    render_promotion_warning,
    render_retention_unwritable_reason,
    render_unconfigured_reason,
    render_unknown_outcome_reason,
    render_unknown_outcome_resolution_failed_reason,
};

/// Renders why a journal remains after replay.
///
/// # Parameters
///
/// - `reason`: typed reason the recovery workflow kept the journal.
///
/// # Returns
///
/// The reason clause, without a trailing newline.
#[must_use]
pub fn render_kept_reason(reason: &KeptReason) -> String {
    match reason {
        KeptReason::ClaimFailed { detail } => render_claim_failure(detail),
        KeptReason::FenceUnverified { detail } => render_fence_failure(detail),
        KeptReason::Ownerless => render_ownerless_keep_reason(),
        KeptReason::JournalReadFailed { path, detail } => render_journal_read_failure(path, detail),
        KeptReason::JournalOpenFailed { detail } => render_journal_open_failure(detail),
        KeptReason::JournalRepersistFailed { detail } => render_journal_repersist_failure(detail),
        KeptReason::ResolutionRefused(failure) => match failure {
            ResolutionFailure::UnprovenRoot { detail } => {
                render_unproven_root_resolution_failed_reason(detail)
            }
            ResolutionFailure::UnaccountedAddress { detail } => {
                render_unaccounted_address_resolution_failed_reason(detail)
            }
        },
        KeptReason::CleanupUnverified => render_cleanup_unverified_reason(),
        KeptReason::UnconfiguredRetainedVolume { .. } => render_unconfigured_reason(),
        KeptReason::ConfigurationUnreadable { detail } => render_config_unreadable_reason(detail),
        KeptReason::UnknownOutcome => render_unknown_outcome_reason(),
        KeptReason::UnknownOutcomeResolutionFailed { detail } => {
            render_unknown_outcome_resolution_failed_reason(detail)
        }
        KeptReason::OutcomeResolutionFailed { detail } => {
            render_outcome_resolution_failed_reason(detail)
        }
        KeptReason::JournalRemovalFailed { detail } => render_journal_removal_failed_reason(detail),
        KeptReason::RetentionUnwritable => render_retention_unwritable_reason(),
    }
}

/// Renders why a recovery override was refused.
///
/// # Parameters
///
/// - `conflict`: contradictory resolutions for one allocation tag.
///
/// # Returns
///
/// The refusal sentence naming the duplicated tag.
#[must_use]
pub fn render_override_conflict(conflict: &OverrideConflict) -> String {
    match conflict {
        OverrideConflict::DuplicateUnprovenRoot { tag } => {
            render_duplicate_unproven_root_resolution_reason(tag)
        }
        OverrideConflict::DuplicateUnaccountedAddress { tag } => {
            render_duplicate_unaccounted_address_resolution_reason(tag)
        }
    }
}
