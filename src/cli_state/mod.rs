//! The `recover` command and the ledger setup `run` and `init` share.
//!
//! Two responsibilities live in this directory, each in its own module with
//! one reason to change:
//!
//! - [`ledger`] opens the journal-backed ledger both workflows fill before provisioning, and warns
//!   when earlier runs left journals behind.
//! - [`recovery`] holds the `mriya recover` workflow: it resolves the journal store, builds the
//!   provider backend, replays each journal through the engine, and settles a journal only after
//!   cleanup verified its postconditions and every retained volume is recorded in configuration.
//!
//! Recovery never deletes a retained volume: it verifies the volume is present
//! and detached, prints the configuration setting that would make it reusable,
//! and removes the journal only after cleanup verified its postconditions.
//! Cleanup and settlement are separate decisions. Cleanup acts on the
//! dispositions recorded in the journal, preserving a cache whose formatting
//! may have started while leaving the helper instance's local root owned.
//! Settlement then reads the effective configuration again and keeps the
//! journal until every retained volume it verified is recorded there, so a
//! setting removed during cleanup cannot settle the journal. Owned-volume
//! deletion shares a cross-process guard with configuration writes, which
//! closes the race between configuring a cache and cleanup deleting it.

#[cfg(test)]
mod domain_contract;
mod ledger;
mod recovery;

pub(crate) use ledger::{open_ledger, warn_about_pending_journals};
pub(crate) use recovery::{RecoverError, RecoverInputs, recover_command, recover_exit_code};
