//! Manifest assertions for the comparison scenarios.

use rstest_bdd_macros::then;

use super::{
    bdd_steps::context,
    test_helpers::{CompareContextResult, StepError},
};

#[then("the manifest records every invocation with round, arm and position")]
fn manifest_invocations(compare_context_result: &CompareContextResult) -> Result<(), StepError> {
    let manifest = recorded_manifest(compare_context_result)?;
    if manifest.invocations.len() != EXPECTED_ARMS.len() {
        return Err(StepError::Assertion(format!(
            "expected {} invocations, got {}",
            EXPECTED_ARMS.len(),
            manifest.invocations.len()
        )));
    }
    check_manifest_bindings(manifest)?;
    for (round_index, (pair, expected_pair)) in manifest
        .invocations
        .chunks(2)
        .zip(EXPECTED_ARMS.chunks(2))
        .enumerate()
    {
        let round = u32::try_from(round_index).unwrap_or(u32::MAX) + 1;
        check_round(pair, expected_pair, round)?;
    }
    Ok(())
}

/// The arm expected at each position of the five-pair schedule.
const EXPECTED_ARMS: [&str; 10] = [
    "baseline",
    "candidate",
    "candidate",
    "baseline",
    "baseline",
    "candidate",
    "candidate",
    "baseline",
    "baseline",
    "candidate",
];

/// Returns the recorded manifest, reporting when the scenario made none.
fn recorded_manifest(
    compare_context_result: &CompareContextResult,
) -> Result<&mriya::RunManifest, StepError> {
    context(compare_context_result)?
        .manifest
        .as_ref()
        .ok_or_else(|| StepError::Assertion(String::from("the comparison recorded no manifest")))
}

/// Checks the timestamps and arm bindings every comparison manifest needs.
fn check_manifest_bindings(manifest: &mriya::RunManifest) -> Result<(), StepError> {
    if manifest.ready_at.is_none() || manifest.synced_at.is_none() {
        return Err(StepError::Assertion(format!(
            "the manifest must record ready and sync timestamps: ready={:?} synced={:?}",
            manifest.ready_at, manifest.synced_at
        )));
    }
    if let Some(source) = manifest.sources.iter().find(|source| source.arm.is_none()) {
        return Err(StepError::Assertion(format!(
            "a staged source is not bound to an arm: {source:?}"
        )));
    }
    Ok(())
}

/// Checks the two invocations of one round.
fn check_round(
    pair: &[mriya::InvocationRecord],
    expected_arms: &[&str],
    round: u32,
) -> Result<(), StepError> {
    for (position_index, (invocation, expected_arm)) in
        pair.iter().zip(expected_arms.iter()).enumerate()
    {
        let position = u32::try_from(position_index).unwrap_or(0) + 1;
        if !invocation_matches(invocation, round, position, expected_arm) {
            return Err(StepError::Assertion(format!(
                "invocation round {round} position {position} is {:?} round {:?} \
                 position {:?}, expected {expected_arm}",
                invocation.arm, invocation.round, invocation.position
            )));
        }
    }
    Ok(())
}

/// Reports whether one recorded invocation matches its scheduled labels.
fn invocation_matches(
    invocation: &mriya::InvocationRecord,
    round: u32,
    position: u32,
    expected_arm: &str,
) -> bool {
    invocation.round == Some(round)
        && invocation.position == Some(position)
        && invocation.arm.as_deref() == Some(expected_arm)
}
