//! Guard for create responses whose public addresses could not be accounted
//! for.
//!
//! A create response may report one or more public addresses without a usable
//! identifier, or with an allocation type that could not be verified. Deleting
//! the server could then lose the only route to an address that survives it,
//! so the ledger records that uncertainty in the same durable snapshot as the
//! server and keeps owned servers undeleted until every reported entry is
//! accounted for.
//!
//! - [`ResourceLedger::mark_public_addresses_unaccounted`] records the guard.
//! - [`ResourceLedger::has_unaccounted_public_addresses`] reports whether any entry remains
//!   unresolved.
//! - [`ResourceLedger::unaccounted_public_addresses`] returns the recorded entries.
//! - [`ResourceLedger::resolve_unaccounted_public_address`] records an operator-verified owned
//!   dynamic address, removes that entry from the unresolved set, and clears the guard only after
//!   the last entry is resolved. An address whose count is unknown cannot be resolved this way.
//! - [`ResourceLedger::settle_unaccounted_public_addresses_removed`] clears every entry and the
//!   guard after the operator confirms the addresses and their server were removed.
//!
//! Both exits clear the shared unknown-outcome flag only when no unproven-root marker remains, so
//! resolving one uncertainty cannot hide another that still blocks cleanup and journal clearance.

use super::ResourceLedger;
use crate::ownership::{
    Disposition,
    LedgerPersistError,
    ResourceKind,
    ResourceRef,
    UnaccountedPublicAddress,
};

impl ResourceLedger {
    /// Marks that a create response reported a public address which could not
    /// be accounted for, and persists that fact.
    ///
    /// A guard set without recorded entries gains one unknown-count entry,
    /// because the number of addresses it stands for cannot be established.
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
        if state.unaccounted_public_addresses.is_empty() {
            state
                .unaccounted_public_addresses
                .push(UnaccountedPublicAddress::UnknownCount);
        }
        self.persist_state(&mut state)
    }

    /// Reports whether a create response reported a public address which could
    /// not be accounted for or whose allocation type could not be verified.
    #[must_use]
    pub fn has_unaccounted_public_addresses(&self) -> bool {
        self.lock().public_addresses_unaccounted
    }

    /// Returns every public address the create response reported that has not
    /// yet been resolved.
    ///
    /// An unknown-count entry appears when the number of reported addresses
    /// could not be established.
    #[must_use]
    pub fn unaccounted_public_addresses(&self) -> Vec<UnaccountedPublicAddress> {
        self.lock().unaccounted_public_addresses.clone()
    }

    /// Records one operator-verified owned dynamic public address and removes
    /// it from the unaccounted set.
    ///
    /// The guard clears only when no unaccounted entry remains; until then the
    /// unknown-outcome flag stays set and every other unresolved address keeps
    /// its existing disposition, so cleanup cannot delete an address whose
    /// ownership is unproven or release its server. When the last entry is
    /// resolved, the unknown-outcome flag clears only if no unproven-root
    /// marker remains. An entry whose count is
    /// unknown represents one or more addresses, so a single identifier cannot
    /// resolve it; the operator must confirm removal with `TAG=removed`. If the
    /// identifier was already recorded as an owned dynamic address, applying
    /// the same resolution again is idempotent, which makes a rerun after a
    /// partial replay safe.
    ///
    /// # Parameters
    ///
    /// - `address_id`: non-blank provider identifier of the public address the operator verified as
    ///   owned by this run.
    ///
    /// # Errors
    ///
    /// Returns [`LedgerPersistError`] when `address_id` is blank, the journal
    /// does not carry the public-address guard, the identifier is not one of
    /// the recorded unaccounted addresses, the journal records an unknown
    /// number of unaccounted addresses, or the updated snapshot cannot be
    /// written. On a write failure the in-memory change still stands for this
    /// process.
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
        let listed = state
            .unaccounted_public_addresses
            .iter()
            .any(|entry| entry.id() == Some(trimmed));
        if listed {
            state
                .unaccounted_public_addresses
                .retain(|entry| entry.id() != Some(trimmed));
            state.upsert(
                ResourceRef::public_ip(trimmed, zone, true),
                Disposition::Owned,
            );
        } else if !is_owned_dynamic_ip(&state.entries, trimmed) {
            let has_unknown_count = state
                .unaccounted_public_addresses
                .contains(&UnaccountedPublicAddress::UnknownCount);
            if has_unknown_count {
                return Err(LedgerPersistError::new(format!(
                    "the journal records an unknown number of unaccounted public addresses, so \
                     {trimmed} cannot resolve them; confirm removal with TAG=removed"
                )));
            }
            let Some(position) = state
                .unaccounted_public_addresses
                .iter()
                .position(|entry| *entry == UnaccountedPublicAddress::Unidentified)
            else {
                return Err(LedgerPersistError::new(format!(
                    "the journal does not list {trimmed} as an unaccounted public address"
                )));
            };
            state.unaccounted_public_addresses.remove(position);
            state.upsert(
                ResourceRef::public_ip(trimmed, zone, true),
                Disposition::Owned,
            );
        }
        if state.unaccounted_public_addresses.is_empty() {
            state.public_addresses_unaccounted = false;
            state.outcome_unknown = state.root_unproven;
        }
        self.persist_state(&mut state)
    }

    /// Clears the public-address guard after the operator confirms every
    /// unaccounted address and their server were removed.
    ///
    /// The recorded entries clear in the same snapshot, and the unknown-outcome
    /// flag clears with them only when no unproven-root marker remains: the
    /// operator's confirmation resolves every allocation the guard protected,
    /// so cleanup may settle the journal once it verifies the recorded
    /// resources.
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
        state.unaccounted_public_addresses.clear();
        state.outcome_unknown = state.root_unproven;
        self.persist_state(&mut state)
    }
}

/// Reports whether `address_id` is already recorded as an owned dynamic IP.
fn is_owned_dynamic_ip(entries: &[super::LedgerEntry], address_id: &str) -> bool {
    entries.iter().any(|entry| {
        entry.resource.matches(ResourceKind::PublicIp, address_id)
            && entry.disposition == Disposition::Owned
            && entry.resource.ip_dynamic() == Some(true)
    })
}
