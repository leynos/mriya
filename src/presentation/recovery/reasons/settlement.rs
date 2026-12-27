//! Reason clauses for settlement, retention, and configuration decisions.

use crate::ownership::LedgerError;

/// Renders why a retained volume keeps the journal.
///
/// # Returns
///
/// The reason clause, without a trailing newline.
#[must_use]
pub fn render_unconfigured_reason() -> String {
    String::from("a retained volume is not recorded in configuration yet")
}

/// Renders why an unreadable configuration keeps the journal.
///
/// # Parameters
///
/// - `detail`: failure detail from the configuration read.
///
/// # Returns
///
/// The reason clause, without a trailing newline.
#[must_use]
pub fn render_config_unreadable_reason(detail: &str) -> String {
    format!("the effective configuration could not be read: {detail}")
}

/// Renders why an unknown outcome keeps the journal.
///
/// # Returns
///
/// The reason clause, without a trailing newline.
#[must_use]
pub fn render_unknown_outcome_reason() -> String {
    String::from("an allocation outcome is unknown; the journal is kept")
}

/// Renders why resolving an unknown outcome could not be written.
///
/// # Parameters
///
/// - `detail`: persistence failure detail.
///
/// # Returns
///
/// The reason clause, without a trailing newline.
#[must_use]
pub fn render_unknown_outcome_resolution_failed_reason(detail: &str) -> String {
    format!("an allocation outcome is unknown and its resolution could not be written: {detail}")
}

/// Renders why a resolved outcome could not be written.
///
/// # Parameters
///
/// - `detail`: persistence failure detail.
///
/// # Returns
///
/// The reason clause, without a trailing newline.
#[must_use]
pub fn render_outcome_resolution_failed_reason(detail: &str) -> String {
    format!("the resolved outcome could not be written: {detail}")
}

/// Renders why the journal could not be removed.
///
/// # Parameters
///
/// - `detail`: persistence failure detail.
///
/// # Returns
///
/// The reason clause, without a trailing newline.
#[must_use]
pub fn render_journal_removal_failed_reason(detail: &str) -> String {
    format!("the journal could not be removed: {detail}")
}

/// Renders why a retention write failure keeps the journal.
///
/// # Returns
///
/// The reason clause, without a trailing newline.
#[must_use]
pub fn render_retention_unwritable_reason() -> String {
    String::from("the configured volume's retention could not be written to the journal")
}

/// Renders the warning for a configured volume preserved only in memory.
///
/// # Parameters
///
/// - `volume_id`: configured cache volume that could not be promoted durably.
/// - `error`: promotion failure.
///
/// # Returns
///
/// The warning detail, without a trailing newline.
#[must_use]
pub fn render_promotion_warning(volume_id: &str, error: &LedgerError) -> String {
    format!(
        "the configured volume {volume_id} was preserved in memory, but its retention could \
         not be written to the journal: {error}"
    )
}
