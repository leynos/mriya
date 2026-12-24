//! Operator-facing reason text for recovery and settlement decisions.
//!
//! The recovery engine keeps its decisions typed and stores the rendered
//! reason only as data carried to the command. The engine and settlement
//! reason renderers live in separate modules so each module stays a small,
//! focused set of formatters. This module re-exports both.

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
