//! Wrapper-outcome, injected-clock and cache-routing steps for comparisons.

use mriya::WrapperOutcome;
use rstest_bdd_macros::{given, then};

use super::{
    bdd_steps::context,
    test_helpers::{
        COMPARE_NOW_UNIX,
        CompareContextResult,
        CompareOutcome,
        StepError,
        UNREADABLE_CLOCK,
        arm_of,
        workload_payloads,
    },
};

#[given("build caches are routed per arm")]
fn route_build_caches(
    compare_context_result: CompareContextResult,
) -> Result<CompareContextResult, StepError> {
    let mut run = compare_context_result?;
    run.sync_config.route_build_caches = true;
    Ok(Ok(run))
}

#[then("each arm exports its own build target directory")]
fn per_arm_target_dirs(compare_context_result: &CompareContextResult) -> Result<(), StepError> {
    let run = context(compare_context_result)?;
    let mount = run.sync_config.volume_mount_path.as_str();
    let payloads = workload_payloads(run);
    let mut targets = Vec::new();
    for payload in &payloads {
        let Some(arm) = arm_of(payload, run.sync_config.remote_path.as_str()) else {
            return Err(StepError::Assertion(format!(
                "a workload invocation named no known arm: {payload}"
            )));
        };
        let expected = format!("CARGO_TARGET_DIR={mount}/target/{arm}");
        if !payload.contains(&expected) {
            return Err(StepError::Assertion(format!(
                "expected the {arm} arm to export {expected}: {payload}"
            )));
        }
        targets.push(format!("{mount}/target/{arm}"));
    }
    let distinct = targets
        .iter()
        .collect::<std::collections::BTreeSet<_>>()
        .len();
    if payloads.is_empty() || distinct < 2 {
        Err(StepError::Assertion(format!(
            "expected each arm to use a distinct target directory, got {targets:?}"
        )))
    } else {
        Ok(())
    }
}

#[given("the comparison request has a future deadline")]
fn future_deadline(
    compare_context_result: CompareContextResult,
) -> Result<CompareContextResult, StepError> {
    let mut run = compare_context_result?;
    // A future expiry makes the schedule wrap each invocation with the
    // bounded wrapper, which is what emits the authenticated marker lines.
    // It is measured from the injected clock so the scenario is deterministic.
    run.request.expires_at_unix_seconds = Some(COMPARE_NOW_UNIX + 3_600);
    Ok(Ok(run))
}

#[given("the comparison clock cannot be read")]
fn unreadable_clock(
    compare_context_result: CompareContextResult,
) -> Result<CompareContextResult, StepError> {
    let mut run = compare_context_result?;
    run.clock = &UNREADABLE_CLOCK;
    Ok(Ok(run))
}

#[given("the comparison runner fails the wrapper at invocation \"{at}\"")]
fn fail_wrapper_at(
    compare_context_result: CompareContextResult,
    at: usize,
) -> Result<CompareContextResult, StepError> {
    let run = compare_context_result?;
    run.runner
        .wrapper_outcome_at(at, WrapperOutcome::WrapperFailed);
    Ok(Ok(run))
}

#[given("the comparison runner expires the wrapper at invocation \"{at}\"")]
fn expire_wrapper_at(
    compare_context_result: CompareContextResult,
    at: usize,
) -> Result<CompareContextResult, StepError> {
    let run = compare_context_result?;
    run.runner
        .wrapper_outcome_at(at, WrapperOutcome::DeadlineExceeded);
    Ok(Ok(run))
}

#[given("the comparison request expires at the injected clock")]
fn expire_at_clock(
    compare_context_result: CompareContextResult,
) -> Result<CompareContextResult, StepError> {
    let mut run = compare_context_result?;
    run.request.expires_at_unix_seconds = Some(COMPARE_NOW_UNIX);
    Ok(Ok(run))
}

#[then("the comparison error mentions \"{text}\"")]
fn comparison_error_mentions(
    compare_context_result: &CompareContextResult,
    text: String,
) -> Result<(), StepError> {
    let run = context(compare_context_result)?;
    match run.outcome.as_ref() {
        Some(CompareOutcome::Failure(message)) if message.contains(&text) => Ok(()),
        other => Err(StepError::Assertion(format!(
            "expected a failure mentioning `{text}`, got {other:?}"
        ))),
    }
}

/// Returns the remote payloads the runner sent through SSH.
fn ssh_payloads(run: &super::test_helpers::CompareContext) -> Vec<String> {
    run.runner
        .invocations()
        .into_iter()
        .filter(|invocation| invocation.program == run.sync_config.ssh_bin)
        .filter_map(|invocation| {
            invocation
                .args
                .last()
                .map(|arg| arg.to_string_lossy().into_owned())
        })
        .collect()
}

#[then("the arm target directories were prepared")]
fn arm_targets_prepared(compare_context_result: &CompareContextResult) -> Result<(), StepError> {
    let run = context(compare_context_result)?;
    let expected = "sudo mkdir -p /mriya/target/baseline /mriya/target/candidate";
    if ssh_payloads(run)
        .iter()
        .any(|payload| payload.contains(expected))
    {
        Ok(())
    } else {
        Err(StepError::Assertion(String::from(
            "expected the arm target preparation command",
        )))
    }
}

#[then("no arm target preparation command ran")]
fn no_arm_targets_prepared(compare_context_result: &CompareContextResult) -> Result<(), StepError> {
    let run = context(compare_context_result)?;
    if ssh_payloads(run)
        .iter()
        .all(|payload| !payload.contains("sudo mkdir -p /mriya/target"))
    {
        Ok(())
    } else {
        Err(StepError::Assertion(String::from(
            "arm target preparation ran while routing was disabled",
        )))
    }
}

#[then("each arm workload exports its staged source facts")]
fn each_arm_exports_source_facts(
    compare_context_result: &CompareContextResult,
) -> Result<(), StepError> {
    let run = context(compare_context_result)?;
    let manifest = run
        .manifest
        .as_ref()
        .ok_or_else(|| StepError::Assertion(String::from("the manifest was not recorded")))?;
    let payloads = workload_payloads(run);
    if payloads.is_empty() {
        return Err(StepError::Assertion(String::from(
            "no workload payload was recorded",
        )));
    }
    for payload in &payloads {
        let some_arm = arm_of(payload, run.sync_config.remote_path.as_str()).ok_or_else(|| {
            StepError::Assertion(format!(
                "a workload invocation named no known arm: {payload}"
            ))
        })?;
        let identity = manifest
            .sources
            .iter()
            .find(|source| source.arm.as_deref() == Some(some_arm.as_str()))
            .ok_or_else(|| {
                StepError::Assertion(format!(
                    "no manifest source was recorded for arm {some_arm}"
                ))
            })?;
        let commit = identity.commit.as_deref().unwrap_or_default();
        let has_commit = payload.contains(&format!("MRIYA_SOURCE_COMMIT={commit};"))
            || payload.contains(&format!("MRIYA_SOURCE_COMMIT='{commit}';"));
        let digest = identity.tree_digest.as_str();
        let has_digest = payload.contains(&format!("MRIYA_SOURCE_DIGEST={digest};"))
            || payload.contains(&format!("MRIYA_SOURCE_DIGEST='{digest}';"));
        if !has_commit || !has_digest {
            return Err(StepError::Assertion(format!(
                "the {some_arm} workload did not export its source identity: {payload}"
            )));
        }
    }
    Ok(())
}
