//! Step definitions for the paired-comparison scenarios.

use mriya::provenance::RunStatus;
use rstest_bdd_macros::{given, then, when};

use super::test_helpers::{
    CompareContext,
    CompareOutcome,
    StepError,
    arm_of,
    run_comparison,
    workload_payloads,
};

#[given("a comparison backend and two staged working-tree arms")]
#[expect(
    clippy::unnecessary_wraps,
    reason = "the rstest-bdd step signature returns the fixture state"
)]
fn staged_two_arms(compare_context: CompareContext) -> Result<CompareContext, StepError> {
    // The fixture creates the two source trees; they are staged immediately
    // before the comparison so the staging cost is not part of the schedule.
    Ok(compare_context)
}

#[given("the comparison runner records every invocation")]
#[expect(
    clippy::unnecessary_wraps,
    reason = "the rstest-bdd step signature returns the fixture state"
)]
fn record_invocations(compare_context: CompareContext) -> Result<CompareContext, StepError> {
    // The runner records every command unconditionally; the workload marker is
    // set at run time, when the scenario's command is known.
    Ok(compare_context)
}

#[given("the comparison runner fails workload \"{at}\" with exit code \"{code}\"")]
#[expect(
    clippy::unnecessary_wraps,
    reason = "the rstest-bdd step signature returns the fixture state"
)]
fn fail_workload(
    compare_context: CompareContext,
    at: usize,
    code: i32,
) -> Result<CompareContext, StepError> {
    compare_context.runner.fail_workload_at(at, code);
    Ok(compare_context)
}

#[given("the comparison backend fails during teardown")]
#[expect(
    clippy::unnecessary_wraps,
    reason = "the rstest-bdd step signature returns the fixture state"
)]
fn fail_teardown(compare_context: CompareContext) -> Result<CompareContext, StepError> {
    compare_context.backend.fail_on_destroy();
    Ok(compare_context)
}

#[given("the comparison request expires before provisioning")]
#[expect(
    clippy::unnecessary_wraps,
    reason = "the rstest-bdd step signature returns the fixture state"
)]
fn expire_before_provisioning(
    mut compare_context: CompareContext,
) -> Result<CompareContext, StepError> {
    compare_context.request.expires_at_unix_seconds = Some(1);
    Ok(compare_context)
}

#[when("I run a five-pair comparison for \"{command}\"")]
fn run_five_pairs(
    mut compare_context: CompareContext,
    command: String,
) -> Result<CompareContext, StepError> {
    compare_context.command = command;
    compare_context.pairs = 5;
    run_comparison(&mut compare_context)?;
    Ok(compare_context)
}

#[then("one instance was created and one destroyed")]
fn one_instance(compare_context: &CompareContext) -> Result<(), StepError> {
    if compare_context.backend.create_calls() == 1 && compare_context.backend.destroy_calls() == 1 {
        Ok(())
    } else {
        Err(StepError::Assertion(format!(
            "expected one create and one destroy, got {} and {}",
            compare_context.backend.create_calls(),
            compare_context.backend.destroy_calls()
        )))
    }
}

#[then("no instance was created or destroyed")]
fn no_instance(compare_context: &CompareContext) -> Result<(), StepError> {
    if compare_context.backend.create_calls() == 0 && compare_context.backend.destroy_calls() == 0 {
        Ok(())
    } else {
        Err(StepError::Assertion(format!(
            "expected no lifecycle calls, got {} creates and {} destroys",
            compare_context.backend.create_calls(),
            compare_context.backend.destroy_calls()
        )))
    }
}

#[then("each arm was synced into its own directory")]
fn distinct_destinations(compare_context: &CompareContext) -> Result<(), StepError> {
    let remote_path = compare_context.sync_config.remote_path.as_str();
    let destinations = compare_context
        .runner
        .invocations()
        .into_iter()
        .filter(|invocation| invocation.program == compare_context.sync_config.rsync_bin)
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
fn alternating_order(compare_context: &CompareContext) -> Result<(), StepError> {
    let remote_path = compare_context.sync_config.remote_path.as_str();
    let actual = workload_payloads(compare_context)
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
fn manifest_invocations(compare_context: &CompareContext) -> Result<(), StepError> {
    let Some(manifest) = compare_context.manifest.as_ref() else {
        return Err(StepError::Assertion(String::from(
            "the comparison did not record a manifest",
        )));
    };
    if manifest.invocations.len() != 10 {
        return Err(StepError::Assertion(format!(
            "expected ten invocations, got {}",
            manifest.invocations.len()
        )));
    }

    let expected_arms = [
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
    for (round_index, (pair, expected_pair)) in manifest
        .invocations
        .chunks(2)
        .zip(expected_arms.chunks(2))
        .enumerate()
    {
        let round = u32::try_from(round_index).unwrap_or(u32::MAX) + 1;
        for (position_index, (invocation, expected_arm)) in
            pair.iter().zip(expected_pair.iter()).enumerate()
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
fn exit_code(compare_context: &CompareContext, code: i32) -> Result<(), StepError> {
    match compare_context.outcome.as_ref() {
        Some(CompareOutcome::Exit(actual)) if *actual == code => Ok(()),
        other => Err(StepError::Assertion(format!(
            "expected exit code {code}, got {other:?}"
        ))),
    }
}

#[then("the comparison stopped after \"{count}\" workload invocations")]
fn stopped_after(compare_context: &CompareContext, count: usize) -> Result<(), StepError> {
    let actual = compare_context.runner.workload_count();
    if actual == count {
        Ok(())
    } else {
        Err(StepError::Assertion(format!(
            "expected {count} workload invocations, got {actual}"
        )))
    }
}

#[then("the comparison failed")]
fn comparison_failed(compare_context: &CompareContext) -> Result<(), StepError> {
    match compare_context.outcome.as_ref() {
        Some(CompareOutcome::Failure(_)) => Ok(()),
        other => Err(StepError::Assertion(format!(
            "expected a lifecycle failure, got {other:?}"
        ))),
    }
}

#[then("the manifest status is \"{status}\"")]
fn manifest_status(compare_context: &CompareContext, status: String) -> Result<(), StepError> {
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
    let Some(manifest) = compare_context.manifest.as_ref() else {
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
fn teardown_failed(compare_context: &CompareContext) -> Result<(), StepError> {
    let Some(teardown) = compare_context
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
