//! Ledger creation and the pending-journal warning for `run` and `init`.
//!
//! Both workflows open a journal-backed ledger before provisioning, and both
//! warn when earlier runs left recovery journals behind. This module owns that
//! storage-facing setup and nothing else: how a journal is replayed belongs to
//! [`super::recovery`], so a change to the recovery command leaves this module
//! untouched.
//!
//! The state-directory environment is a parameter rather than an ambient read,
//! so a test can point the ledger at an isolated directory.

use std::{io::Write, sync::Arc};

use mriya::{
    AllocationScope,
    AllocationTag,
    JournalError,
    JournalStore,
    LedgerSink,
    ResourceLedger,
};

use crate::CliError;

/// Opens a journal-backed ledger for a new allocation.
///
/// # Parameters
///
/// - `scope`: the zone and project every recorded resource belongs to.
/// - `env`: environment that resolves the state directory.
///
/// # Errors
///
/// Returns [`CliError::Config`] when the state directory cannot be resolved.
pub(crate) fn open_ledger(
    scope: AllocationScope,
    env: &impl mockable::Env,
) -> Result<ResourceLedger, CliError> {
    let store = JournalStore::from_env(env).map_err(|error| CliError::Config(error.to_string()))?;
    open_ledger_with(&store, scope, &mriya::recovery::AmbientIdentity)
        .map_err(|error| CliError::Config(error.to_string()))
}

/// Opens a journal-backed ledger in an explicit store.
/// # Errors
///
/// Returns the identity-read failure when the journal owner cannot be read.
pub(crate) fn open_ledger_with(
    store: &JournalStore,
    scope: AllocationScope,
    identity: &dyn mriya::recovery::IdentitySource,
) -> Result<ResourceLedger, JournalError> {
    let tag = AllocationTag::generate();
    let journal = store.handle(&tag, identity)?;
    let sink: Arc<dyn LedgerSink> = Arc::new(journal);
    Ok(ResourceLedger::with_tag(scope, tag, Some(sink)))
}

/// Warns on `target` when earlier runs left recovery journals behind.
///
/// # Parameters
///
/// - `env`: environment that resolves the state directory.
/// - `target`: writer that receives the warning, if any journals remain.
///
/// # Returns
///
/// `Ok(())` after any warning was written, including when no journal exists.
///
/// # Errors
///
/// Returns the store-resolution or journal-listing failure instead of dropping
/// it. A caller that cannot check for pending journals would otherwise report a
/// clean run while leaving resources recovery has not reconciled; the caller
/// decides whether that is fatal or only a warning.
pub(crate) fn warn_about_pending_journals(
    env: &impl mockable::Env,
    target: &mut impl Write,
) -> Result<(), JournalError> {
    let store = JournalStore::from_env(env)?;
    warn_about_pending_journals_with(&store, target)
}

/// Warns on `target` when `store` already holds recovery journals.
///
/// This is the read-only seam: it inspects the store it is given and writes
/// nothing to the state directory, so a test can pass a store rooted in a
/// temporary directory.
///
/// # Errors
///
/// Returns the journal-listing failure rather than treating an unreadable
/// directory as empty.
pub(crate) fn warn_about_pending_journals_with(
    store: &JournalStore,
    target: &mut impl Write,
) -> Result<(), JournalError> {
    let paths = store.journals()?;
    warn_with(store, &paths, target);
    Ok(())
}

/// Writes the pending-journal warning, if any journals remain.
pub(crate) fn warn_with(
    store: &JournalStore,
    paths: &[camino::Utf8PathBuf],
    target: &mut impl Write,
) {
    if paths.is_empty() {
        return;
    }
    writeln!(
        target,
        "warning: {} recovery journal(s) from earlier runs remain in {}; run `mriya recover` to clean them up",
        paths.len(),
        store.root()
    )
    .ok();
}

#[cfg(test)]
mod tests;
