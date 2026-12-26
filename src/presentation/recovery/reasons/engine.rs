//! Reason clauses for recovery claim, read, and cleanup decisions.

use camino::Utf8Path;

/// Renders why a claim could not be taken.
///
/// # Parameters
///
/// - `detail`: failure raised while opening, creating, or reclaiming the claim.
///
/// # Returns
///
/// The reason clause, without a trailing newline.
#[must_use]
pub fn render_claim_failure(detail: &str) -> String {
    format!("the claim could not be taken: {detail}")
}

/// Renders why the migration fence could not be verified before replay.
///
/// # Parameters
///
/// - `detail`: fence-verification failure.
///
/// # Returns
///
/// The reason clause, without a trailing newline.
#[must_use]
pub fn render_fence_failure(detail: &str) -> String {
    format!("the migration fence could not be verified before replay: {detail}")
}

/// Renders why an ownerless journal is kept without `--force`.
///
/// # Returns
///
/// The reason clause, without a trailing newline.
#[must_use]
pub fn render_ownerless_keep_reason() -> String {
    String::from(concat!(
        "the owning process could not be identified; rerun `mriya recover --force` ",
        "once no run is active"
    ))
}

/// Renders why a journal could not be read.
///
/// # Parameters
///
/// - `path`: journal path that failed to load.
/// - `detail`: failure raised while reading the journal.
///
/// # Returns
///
/// The reason clause, without a trailing newline.
#[must_use]
pub fn render_journal_read_failure(path: &Utf8Path, detail: &str) -> String {
    format!("could not read {path}: {detail}")
}

/// Renders why a journal could not be opened.
///
/// # Parameters
///
/// - `detail`: failure raised while opening the journal.
///
/// # Returns
///
/// The reason clause, without a trailing newline.
#[must_use]
pub fn render_journal_open_failure(detail: &str) -> String {
    format!("the journal could not be opened: {detail}")
}

/// Renders why a journal could not be re-persisted.
///
/// # Parameters
///
/// - `detail`: persistence failure raised while restoring the ledger.
///
/// # Returns
///
/// The reason clause, without a trailing newline.
#[must_use]
pub fn render_journal_repersist_failure(detail: &str) -> String {
    format!("the journal could not be re-persisted: {detail}")
}

/// Renders why cleanup did not verify every resource.
///
/// # Returns
///
/// The reason clause, without a trailing newline.
#[must_use]
pub fn render_cleanup_unverified_reason() -> String {
    String::from("cleanup could not verify every resource")
}

/// Renders why an operator-supplied unproven-root resolution was refused.
///
/// # Parameters
///
/// - `detail`: persistence or validation failure detail.
///
/// # Returns
///
/// The reason clause, without a trailing newline.
#[must_use]
pub fn render_unproven_root_resolution_failed_reason(detail: &str) -> String {
    format!("the unproven-root resolution could not be recorded: {detail}")
}

/// Renders why more than one resolution was supplied for the same journal.
///
/// # Parameters
///
/// - `tag`: allocation tag that appears more than once.
///
/// # Returns
///
/// The reason clause, without a trailing newline.
#[must_use]
pub fn render_duplicate_unproven_root_resolution_reason(tag: &str) -> String {
    format!("more than one unproven-root resolution was supplied for {tag}")
}

/// Renders why an operator-supplied unaccounted-address resolution was refused.
///
/// # Parameters
///
/// - `detail`: persistence or validation failure detail.
///
/// # Returns
///
/// The reason clause, without a trailing newline.
#[must_use]
pub fn render_unaccounted_address_resolution_failed_reason(detail: &str) -> String {
    format!("the unaccounted-address resolution could not be recorded: {detail}")
}

/// Renders why more than one resolution was supplied for the same journal.
///
/// # Parameters
///
/// - `tag`: allocation tag that appears more than once.
///
/// # Returns
///
/// The reason clause, without a trailing newline.
#[must_use]
pub fn render_duplicate_unaccounted_address_resolution_reason(tag: &str) -> String {
    format!("more than one unaccounted-address resolution was supplied for {tag}")
}
