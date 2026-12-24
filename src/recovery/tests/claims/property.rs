//! Generated claim step sequences checked for exclusive ownership.
//!
//! A bounded sequence of claim attempts, releases, collective drops, and
//! stale-claim seeds runs against one temporary journal. After every step at
//! most one `JournalClaim` may hold the journal, a live holder must exclude
//! another claimant, and an unheld journal must be claimable.

use proptest::prelude::*;

use super::{JournalDir, journal_dir, journal_in, lock_path, write_file};
use crate::recovery::{AmbientIdentity, JournalClaim};

/// A locked, ownerless claim body left by a holder that no longer exists.
const STALE_CLAIM: &str = r#"{"token":"dead","locked":true}"#;

/// One generated interleaving step.
#[derive(Clone, Copy, Debug)]
enum ClaimStep {
    /// A claimant tries to take the journal.
    Attempt(u8),
    /// One held claimant releases its claim.
    Release(u8),
    /// Every held claimant releases its claim together.
    DropAll,
    /// A crashed holder leaves an abandoned locked claim when none is held.
    SeedStale,
}

/// Generates one interleaving step.
fn claim_step() -> impl Strategy<Value = ClaimStep> {
    prop_oneof![
        (0u8..2).prop_map(ClaimStep::Attempt),
        (0u8..2).prop_map(ClaimStep::Release),
        Just(ClaimStep::DropAll),
        Just(ClaimStep::SeedStale),
    ]
}

/// Number of generated claimants.
const CLAIMANTS: usize = 2;

/// Counts the slots that currently hold a claim.
fn holder_count(held: &[Option<JournalClaim>]) -> usize {
    held.iter().filter(|slot| slot.is_some()).count()
}

/// Attempts one claim and checks whether a live holder excludes it.
fn attempt_claim(
    dir: &JournalDir,
    journal: &crate::recovery::RecoveryJournal,
    held: &mut [Option<JournalClaim>],
    index: u8,
) -> Result<(), TestCaseError> {
    let slot_index = usize::from(index);
    let holder_exists = holder_count(held) > 0;
    let outcome = dir
        .store
        .claim(journal.path(), &AmbientIdentity)
        .map_err(|error| TestCaseError::fail(format!("claim failed: {error}")))?;
    if holder_exists {
        prop_assert!(
            outcome.is_none(),
            "a live claim must exclude a second claimant"
        );
        return Ok(());
    }
    let claim =
        outcome.ok_or_else(|| TestCaseError::fail("an unheld journal must be claimable"))?;
    let slot = held
        .get_mut(slot_index)
        .ok_or_else(|| TestCaseError::fail(format!("claimant {slot_index} has a slot")))?;
    *slot = Some(claim);
    Ok(())
}

/// Seeds an abandoned locked claim only while no claimant holds the journal.
fn seed_stale_if_unheld(
    journal: &crate::recovery::RecoveryJournal,
    held: &[Option<JournalClaim>],
) -> Result<(), TestCaseError> {
    if holder_count(held) == 0 {
        let lock = lock_path(journal).map_err(TestCaseError::fail)?;
        write_file(&lock, STALE_CLAIM);
    }
    Ok(())
}

/// Releases one held claimant's slot.
fn release_claim(held: &mut [Option<JournalClaim>], index: u8) {
    if let Some(slot) = held.get_mut(usize::from(index)) {
        *slot = None;
    }
}

/// Releases every held claimant's slot.
fn drop_all_claims(held: &mut [Option<JournalClaim>]) {
    for slot in held.iter_mut() {
        *slot = None;
    }
}

/// Runs one generated step and checks the exclusion invariant.
fn run_step(
    dir: &JournalDir,
    journal: &crate::recovery::RecoveryJournal,
    held: &mut [Option<JournalClaim>],
    step: ClaimStep,
) -> Result<(), TestCaseError> {
    match step {
        ClaimStep::Attempt(index) => attempt_claim(dir, journal, held, index)?,
        ClaimStep::Release(index) => release_claim(held, index),
        ClaimStep::DropAll => drop_all_claims(held),
        ClaimStep::SeedStale => seed_stale_if_unheld(journal, held)?,
    }
    prop_assert!(
        holder_count(held) <= 1,
        "at most one JournalClaim may hold the journal after {:?}",
        step
    );
    Ok(())
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(64))]

    /// Ordered claim steps never let two `JournalClaim`s hold one journal and
    /// leave it claimable once every holder drops.
    #[test]
    fn claim_steps_never_allow_two_holders(
        stale_initially in any::<bool>(),
        steps in prop::collection::vec(claim_step(), 0..24),
    ) {
        let dir = journal_dir();
        let journal = journal_in(&dir).map_err(TestCaseError::fail)?;
        if stale_initially {
            let lock = lock_path(&journal).map_err(TestCaseError::fail)?;
            write_file(&lock, STALE_CLAIM);
        }
        let mut held: Vec<Option<JournalClaim>> = (0..CLAIMANTS).map(|_| None).collect();

        for step in steps {
            run_step(&dir, &journal, &mut held, step)?;
        }

        drop_all_claims(&mut held);
        let final_claim = dir
            .store
            .claim(journal.path(), &AmbientIdentity)
            .map_err(|error| TestCaseError::fail(format!("final claim failed: {error}")))?;
        prop_assert!(
            final_claim.is_some(),
            "the journal must be claimable once every holder drops"
        );
    }
}
