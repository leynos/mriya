//! Explicit recovery exits for a create-time root left unproven.
//!
//! A journal marked `root_unproven` keeps its owned server undeleted because
//! the root's identity is unknown. Recovery must not infer that identity from
//! a later attachment map: a replacement volume in slot zero proves nothing
//! about the volume the provider created. These mutators are the two explicit
//! operator-driven exits.
//!
//! - [`ResourceLedger::resolve_unproven_root`] records a root identifier the operator verified and
//!   clears the marker in one durable snapshot, so cleanup can resolve that volume through
//!   identity-checked presence reads.
//! - [`ResourceLedger::settle_unproven_root_removed`] clears the marker after the operator confirms
//!   the unproven root was removed. No root identifier is invented; cleanup still treats every
//!   unrecorded attachment as borrowed and preserves it rather than inferring ownership from slot
//!   zero.
//!
//! Both exits clear the shared unknown-outcome flag only when no public-address guard remains, so
//! resolving one uncertainty cannot hide another that still blocks cleanup and journal clearance.

use super::ResourceLedger;
use crate::ownership::LedgerPersistError;

impl ResourceLedger {
    /// Records operator-verified create-time root evidence and clears the
    /// unproven-root marker.
    ///
    /// The identifier is stored as the reported root and the marker is cleared
    /// in the same snapshot. Cleanup then resolves the volume's family or
    /// absence through identity- and scope-checked provider reads; neither
    /// this method nor the caller treats a volume currently attached to the
    /// server as proof of which volume the create reported.
    ///
    /// # Parameters
    ///
    /// - `root_id`: non-blank provider identifier of the volume the operator verified as the
    ///   unproven create-time root.
    ///
    /// # Returns
    ///
    /// `Ok(())` once memory and the journal record the evidence without the
    /// marker.
    ///
    /// The unknown-outcome flag clears in the same snapshot when no
    /// public-address guard remains: supplying the verified create-time root
    /// resolves the unidentified allocation the marker guarded, while a
    /// remaining unaccounted address still keeps cleanup and journal clearance
    /// blocked. A journal retry after a partial cleanup therefore uses the
    /// recorded server and root rather than reconciling the tag again.
    ///
    /// # Errors
    ///
    /// Returns [`LedgerPersistError`] when `root_id` is blank, the journal does
    /// not carry the unproven-root marker, an existing reported root conflicts
    /// with `root_id`, or the updated snapshot cannot be written. On a write
    /// failure the in-memory evidence is still updated for this process.
    ///
    /// # Examples
    ///
    /// ```ignore
    /// ledger
    ///     .record_unproven_creation_durable(Vec::new())
    ///     .expect("the journal records the unproven marker");
    /// ledger
    ///     .resolve_unproven_root("vol-root")
    ///     .expect("the operator supplied verified root evidence");
    /// assert_eq!(ledger.reported_root_id().as_deref(), Some("vol-root"));
    /// assert!(!ledger.has_unproven_root());
    /// ```
    pub fn resolve_unproven_root(&self, root_id: &str) -> Result<(), LedgerPersistError> {
        let trimmed = root_id.trim();
        if trimmed.is_empty() {
            return Err(LedgerPersistError::new(
                "the root volume identifier must not be blank",
            ));
        }
        let mut state = self.lock();
        if !state.root_unproven {
            return Err(LedgerPersistError::new(
                "the journal does not carry the unproven-root marker",
            ));
        }
        if let Some(existing) = state.reported_root_id.as_deref()
            && existing != trimmed
        {
            return Err(LedgerPersistError::new(format!(
                "the journal already records root volume {existing}; \
                 refusing to replace it with {trimmed}"
            )));
        }
        state.reported_root_id = Some(trimmed.to_owned());
        state.root_unproven = false;
        state.outcome_unknown = state.public_addresses_unaccounted;
        self.persist_state(&mut state)
    }

    /// Clears the unproven-root marker after the operator confirms the root
    /// and its server were removed.
    ///
    /// No root identifier is recorded. Without one, cleanup treats every
    /// unrecorded attachment as borrowed and detaches it before deleting a
    /// server, so a volume still in slot zero is preserved rather than
    /// inferred to be the run's root. The unknown-outcome flag clears in the
    /// same snapshot when no public-address guard remains: the operator's
    /// confirmation resolves the unidentified create allocation, and cleanup
    /// verifies the recorded server directly.
    ///
    /// # Returns
    ///
    /// `Ok(())` once memory and the journal no longer carry the marker. A
    /// journal without the marker is already settled.
    ///
    /// # Errors
    ///
    /// Returns [`LedgerPersistError`] when the updated snapshot cannot be
    /// written. The in-memory marker is still cleared for this process.
    ///
    /// # Examples
    ///
    /// ```ignore
    /// ledger
    ///     .record_unproven_creation_durable(Vec::new())
    ///     .expect("the journal records the unproven marker");
    /// ledger
    ///     .settle_unproven_root_removed()
    ///     .expect("the operator confirmed removal");
    /// assert!(!ledger.has_unproven_root());
    /// assert!(ledger.reported_root_id().is_none());
    /// ```
    pub fn settle_unproven_root_removed(&self) -> Result<(), LedgerPersistError> {
        let mut state = self.lock();
        if !state.root_unproven {
            return Ok(());
        }
        state.root_unproven = false;
        state.outcome_unknown = state.public_addresses_unaccounted;
        self.persist_state(&mut state)
    }
}
