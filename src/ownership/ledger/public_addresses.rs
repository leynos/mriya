//! Guard for create responses whose public addresses could not be accounted
//! for.
//!
//! A create response may report a public address without a usable identifier,
//! or with an allocation type that could not be verified. Deleting the server
//! could then lose the only route to an address that survives it, so the
//! ledger records that uncertainty in the same durable snapshot as the server
//! and keeps owned servers undeleted until an operator confirms the addresses
//! were accounted for or removed.
//!
//! - [`ResourceLedger::mark_public_addresses_unaccounted`] records the guard.
//! - [`ResourceLedger::has_unaccounted_public_addresses`] reports whether it is still set.
//! - [`ResourceLedger::resolve_unaccounted_public_address`] records an operator-verified owned
//!   dynamic address and clears the guard in one durable snapshot.
//! - [`ResourceLedger::settle_unaccounted_public_addresses_removed`] clears the guard and the
//!   unknown-outcome flag after the operator confirms the addresses and their server were removed.

use super::ResourceLedger;
use crate::ownership::{Disposition, LedgerPersistError, ResourceRef};

impl ResourceLedger {
    /// Marks that a create response reported a public address which could not
    /// be accounted for, and persists that fact.
    ///
    /// The flag survives a restart because it is part of the journal record:
    /// immediate cleanup and `mriya recover` must keep an owned server
    /// undeleted while this is set. The in-memory flag is still set when the
    /// write fails, so this process keeps the same protection.
    ///
    /// # Errors
    ///
    /// Returns [`LedgerPersistError`] when the updated record cannot be
    /// written. The in-memory flag is still set.
    ///
    /// # Examples
    ///
    /// ```ignore
    /// ledger
    ///     .mark_public_addresses_unaccounted()
    ///     .expect("the journal records the guard");
    /// assert!(ledger.has_unaccounted_public_addresses());
    /// ```
    pub fn mark_public_addresses_unaccounted(&self) -> Result<(), LedgerPersistError> {
        let mut state = self.lock();
        state.public_addresses_unaccounted = true;
        self.persist_state(&mut state)
    }

    /// Reports whether a create response reported a public address which could
    /// not be accounted for or whose allocation type could not be verified.
    #[must_use]
    pub fn has_unaccounted_public_addresses(&self) -> bool {
        self.lock().public_addresses_unaccounted
    }

    /// Records an operator-verified owned dynamic public address and clears
    /// the public-address guard.
    ///
    /// The identifier is stored as an owned dynamic public IP and the guard
    /// clears in the same snapshot, so cleanup can release that address before
    /// deleting the server. The unknown-outcome flag clears with it because
    /// the verified address resolves the allocation the guard protected. If
    /// the journal already recorded that identifier as borrowed from a
    /// salvaged unknown type, the verified ownership replaces it.
    ///
    /// # Parameters
    ///
    /// - `address_id`: non-blank provider identifier of the public address the operator verified as
    ///   owned by this run.
    ///
    /// # Errors
    ///
    /// Returns [`LedgerPersistError`] when `address_id` is blank, the journal
    /// does not carry the public-address guard, or the updated snapshot cannot
    /// be written. On a write failure the in-memory record and cleared guard
    /// still stand for this process.
    ///
    /// # Examples
    ///
    /// ```ignore
    /// ledger
    ///     .mark_public_addresses_unaccounted()
    ///     .expect("the journal records the guard");
    /// ledger
    ///     .resolve_unaccounted_public_address("ip-orphan")
    ///     .expect("the operator verified the address");
    /// assert!(!ledger.has_unaccounted_public_addresses());
    /// ```
    pub fn resolve_unaccounted_public_address(
        &self,
        address_id: &str,
    ) -> Result<(), LedgerPersistError> {
        let trimmed = address_id.trim();
        if trimmed.is_empty() {
            return Err(LedgerPersistError::new(
                "the public address identifier must not be blank",
            ));
        }
        let mut state = self.lock();
        if !state.public_addresses_unaccounted {
            return Err(LedgerPersistError::new(
                "the journal does not carry the public-address guard",
            ));
        }
        let zone = state.scope.zone.clone();
        state.upsert(
            ResourceRef::public_ip(trimmed, zone, true),
            Disposition::Owned,
        );
        state.public_addresses_unaccounted = false;
        state.outcome_unknown = false;
        self.persist_state(&mut state)
    }

    /// Clears the public-address guard after the operator confirms the
    /// unaccounted addresses and their server were removed.
    ///
    /// The unknown-outcome flag clears in the same snapshot: the operator's
    /// confirmation resolves the allocation the guard protected, so cleanup
    /// may settle the journal once it verifies the recorded resources.
    ///
    /// # Returns
    ///
    /// `Ok(())` once memory and the journal no longer carry the guard. A
    /// journal without the guard is already settled.
    ///
    /// # Errors
    ///
    /// Returns [`LedgerPersistError`] when the updated snapshot cannot be
    /// written. The in-memory guard is still cleared for this process.
    ///
    /// # Examples
    ///
    /// ```ignore
    /// ledger
    ///     .mark_public_addresses_unaccounted()
    ///     .expect("the journal records the guard");
    /// ledger
    ///     .settle_unaccounted_public_addresses_removed()
    ///     .expect("the operator confirmed removal");
    /// assert!(!ledger.has_unaccounted_public_addresses());
    /// ```
    pub fn settle_unaccounted_public_addresses_removed(&self) -> Result<(), LedgerPersistError> {
        let mut state = self.lock();
        if !state.public_addresses_unaccounted {
            return Ok(());
        }
        state.public_addresses_unaccounted = false;
        state.outcome_unknown = false;
        self.persist_state(&mut state)
    }
}
