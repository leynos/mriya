//! Step definitions for the paired-comparison scenarios.

use mriya::provenance::RunStatus;
use rstest_bdd_macros::{given, then, when};

use super::test_helpers::{
    CompareContext,
    CompareContextResult,
    CompareOutcome,
    StepError,
    arm_of,
    run_comparison,
    workload_payloads,
};

/// Borrows the comparison context, reporting a setup failure as a step error.
fn context(result: &CompareContextResult) -> Result<&CompareContext, StepError> {
    result
        .as_ref()
        .map_err(|err| StepError::Assertion(err.to_string()))
}

#[given("a comparison backend and two staged working-tree arms")]
fn staged_two_arms(
    compare_context_result: CompareContextResult,
) -> Result<CompareContextResult, StepError> {
    // The fixture creates the two source trees; they are staged immediately
    // before the comparison so the staging cost is not part of the schedule.
    Ok(Ok(compare_context_result?))
}

#[given("the comparison runner records every invocation")]
fn record_invocations(
    compare_context_result: CompareContextResult,
) -> Result<CompareContextResult, StepError> {
    // The runner records every command unconditionally; the workload marker is
    // set at run time, when the scenario's command is known.
    Ok(Ok(compare_context_result?))
}

#[given("the comparison runner fails workload \"{at}\" with exit code \"{code}\"")]
fn fail_workload(
    compare_context_result: CompareContextResult,
    at: usize,
    code: i32,
) -> Result<CompareContextResult, StepError> {
    let run = compare_context_result?;
    run.runner.fail_workload_at(at, code);
    Ok(Ok(run))
}

#[given("the comparison backend fails during teardown")]
fn fail_teardown(
    compare_context_result: CompareContextResult,
) -> Result<CompareContextResult, StepError> {
    let run = compare_context_result?;
    run.backend.fail_on_destroy();
    Ok(Ok(run))
}

#[given("the comparison request expires before provisioning")]
fn expire_before_provisioning(
    compare_context_result: CompareContextResult,
) -> Result<CompareContextResult, StepError> {
    let mut run = compare_context_result?;
    run.request.expires_at_unix_seconds = Some(1);
    Ok(Ok(run))
}

#[given("the comparison is cancelled before provisioning")]
fn cancel_before_provisioning(
    compare_context_result: CompareContextResult,
) -> Result<CompareContextResult, StepError> {
    let mut run = compare_context_result?;
    run.cancel_before_run = true;
    Ok(Ok(run))
}

#[given("the comparison is cancelled during preparation")]
fn cancel_during_preparation(
    compare_context_result: CompareContextResult,
) -> Result<CompareContextResult, StepError> {
    let mut run = compare_context_result?;
    run.cancel_on_directory = true;
    Ok(Ok(run))
}

#[when("I run a five-pair comparison for \"{command}\"")]
fn run_five_pairs(
    compare_context_result: CompareContextResult,
    command: String,
) -> Result<CompareContextResult, StepError> {
    let mut run = compare_context_result?;
    run.command = command;
    run.pairs = 5;
    run_comparison(&mut run)?;
    Ok(Ok(run))
}

#[then("one instance was created and one destroyed")]
fn one_instance(compare_context_result: &CompareContextResult) -> Result<(), StepError> {
    check_lifecycle_calls(compare_context_result, 1, 1)
}

#[then("no instance was created or destroyed")]
fn no_instance(compare_context_result: &CompareContextResult) -> Result<(), StepError> {
    check_lifecycle_calls(compare_context_result, 0, 0)
}

/// Checks the comparison used exactly the expected lifecycle calls.
fn check_lifecycle_calls(
    compare_context_result: &CompareContextResult,
    expected_creates: u32,
    expected_destroys: u32,
) -> Result<(), StepError> {
    let run = context(compare_context_result)?;
    let creates = run.backend.create_calls();
    let destroys = run.backend.destroy_calls();
    if creates == expected_creates && destroys == expected_destroys {
        Ok(())
    } else {
        Err(StepError::Assertion(format!(
            "expected {expected_creates} creates and {expected_destroys} destroys, \
             got {creates} and {destroys}"
        )))
    }
}

#[then("no arm was transferred")]
fn no_arm_transferred(compare_context_result: &CompareContextResult) -> Result<(), StepError> {
    let run = context(compare_context_result)?;
    let transfers = run
        .runner
        .invocations()
        .into_iter()
        .filter(|invocation| invocation.program == run.sync_config.rsync_bin)
        .count();
    if transfers == 0 {
        Ok(())
    } else {
        Err(StepError::Assertion(format!(
            "expected no arm transfer after the interrupt, got {transfers}"
        )))
    }
}

#[then("each arm was synced into its own directory")]
fn distinct_destinations(compare_context_result: &CompareContextResult) -> Result<(), StepError> {
    let run = context(compare_context_result)?;
    let remote_path = run.sync_config.remote_path.as_str();
    let destinations = run
        .runner
        .invocations()
        .into_iter()
        .filter(|invocation| invocation.program == run.sync_config.rsync_bin)
        .filter_map(|invocation| {
            invocation
                .args
                .last()
                .map(|arg| arg.to_string_lossy().into_owned())
        })
        .collect::<Vec<_>>();

    let expected_baseline = format!("{remote_path}/baseline");
    let expected_candidate = format!("{remote_path}/candidate");
    let has_baseline = destinations
        .iter()
        .any(|destination| destination.ends_with(&expected_baseline));
    let has_candidate = destinations
        .iter()
        .any(|destination| destination.ends_with(&expected_candidate));
    let has_both_arms = has_baseline && has_candidate;
    let exactly_one_each = destinations.len() == 2 && has_both_arms;
    if exactly_one_each {
        Ok(())
    } else {
        Err(StepError::Assertion(format!(
            "expected exactly one transfer per arm, got {destinations:?}"
        )))
    }
}

#[then("the workload order alternates A/B then B/A")]
fn alternating_order(compare_context_result: &CompareContextResult) -> Result<(), StepError> {
    let run = context(compare_context_result)?;
    let remote_path = run.sync_config.remote_path.as_str();
    let actual = workload_payloads(run)
        .iter()
        .filter_map(|payload| arm_of(payload, remote_path))
        .collect::<Vec<_>>();
    let expected = vec![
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

    if actual == expected {
        Ok(())
    } else {
        Err(StepError::Assertion(format!(
            "expected alternating order {expected:?}, got {actual:?}"
        )))
    }
}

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

#[then("the comparison exit code is \"{code}\"")]
fn exit_code(compare_context_result: &CompareContextResult, code: i32) -> Result<(), StepError> {
    let run = context(compare_context_result)?;
    match run.outcome.as_ref() {
        Some(CompareOutcome::Exit(actual)) if *actual == code => Ok(()),
        other => Err(StepError::Assertion(format!(
            "expected exit code {code}, got {other:?}"
        ))),
    }
}

#[then("the comparison stopped after \"{count}\" workload invocations")]
fn stopped_after(
    compare_context_result: &CompareContextResult,
    count: usize,
) -> Result<(), StepError> {
    let run = context(compare_context_result)?;
    let actual = run.runner.workload_count();
    if actual == count {
        Ok(())
    } else {
        Err(StepError::Assertion(format!(
            "expected {count} workload invocations, got {actual}"
        )))
    }
}

#[then("the comparison failed")]
fn comparison_failed(compare_context_result: &CompareContextResult) -> Result<(), StepError> {
    let run = context(compare_context_result)?;
    match run.outcome.as_ref() {
        Some(CompareOutcome::Failure(_)) => Ok(()),
        other => Err(StepError::Assertion(format!(
            "expected a lifecycle failure, got {other:?}"
        ))),
    }
}

#[then("the manifest status is \"{status}\"")]
fn manifest_status(
    compare_context_result: &CompareContextResult,
    status: String,
) -> Result<(), StepError> {
    let expected = match status.as_str() {
        "completed" => RunStatus::Completed,
        "command-failed" => RunStatus::CommandFailed,
        "failed" => RunStatus::Failed,
        "interrupted" => RunStatus::Interrupted,
        "expired" => RunStatus::Expired,
        other => {
            return Err(StepError::Assertion(format!(
                "unknown manifest status `{other}`"
            )));
        }
    };
    let run = context(compare_context_result)?;
    let Some(manifest) = run.manifest.as_ref() else {
        return Err(StepError::Assertion(String::from(
            "the comparison did not record a manifest",
        )));
    };
    if manifest.outcome.status == expected {
        Ok(())
    } else {
        Err(StepError::Assertion(format!(
            "expected status {expected:?}, got {:?}",
            manifest.outcome.status
        )))
    }
}

#[then("teardown is recorded as failed")]
fn teardown_failed(compare_context_result: &CompareContextResult) -> Result<(), StepError> {
    let run = context(compare_context_result)?;
    let Some(teardown) = run
        .manifest
        .as_ref()
        .and_then(|manifest| manifest.teardown.as_ref())
    else {
        return Err(StepError::Assertion(String::from(
            "the comparison did not record teardown",
        )));
    };
    if teardown.succeeded {
        Err(StepError::Assertion(String::from(
            "teardown was recorded as successful",
        )))
    } else {
        Ok(())
    }
}
