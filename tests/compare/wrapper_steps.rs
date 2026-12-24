//! Wrapper-outcome, injected-clock and cache-routing steps for comparisons.

use mriya::{
    RunManifest,
    WrapperOutcome,
    provenance::{SourceEnvironment, SourceIdentity},
};
use rstest_bdd_macros::{given, then};

use super::{
    bdd_steps::context,
    test_helpers::{
        ArmSource,
        COMPARE_NOW_UNIX,
        CompareContext,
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

/// Reports whether `payload` exports `name` with `value`.
fn exports(payload: &str, name: &str, value: &str) -> bool {
    payload.contains(&format!("{name}={value};")) || payload.contains(&format!("{name}='{value}';"))
}

/// Returns the shell token for a source's dirty state.
const fn dirty_token(dirty: Option<bool>) -> &'static str {
    match dirty {
        Some(true) => "true",
        Some(false) => "false",
        None => "unknown",
    }
}

/// Returns the fixture source for one arm.
fn fixture_source<'a>(run: &'a CompareContext, arm: &str) -> Result<&'a ArmSource, StepError> {
    run.sources
        .iter()
        .find(|source| source.name == arm)
        .ok_or_else(|| StepError::Assertion(format!("no fixture source exists for arm {arm}")))
}

/// Returns the manifest identity for one arm, checking it names the fixture's
/// known commit.
fn checked_identity<'a>(
    run: &CompareContext,
    manifest: &'a RunManifest,
    arm: &str,
) -> Result<&'a SourceIdentity, StepError> {
    let source = fixture_source(run, arm)?;
    let identity = manifest
        .sources
        .iter()
        .find(|candidate| candidate.arm.as_deref() == Some(arm))
        .ok_or_else(|| {
            StepError::Assertion(format!("no manifest source was recorded for arm {arm}"))
        })?;
    if identity.commit.as_deref() != Some(source.commit.as_str()) {
        return Err(StepError::Assertion(format!(
            "arm {arm} recorded commit {:?}, expected {}",
            identity.commit, source.commit
        )));
    }
    let recorded_dirty = identity.git.as_ref().map(|git| git.dirty);
    if recorded_dirty != Some(source.dirty) {
        return Err(StepError::Assertion(format!(
            "arm {arm} recorded dirty state {recorded_dirty:?}, expected {}",
            source.dirty
        )));
    }
    Ok(identity)
}

/// Checks one workload payload's source-fact exports against its manifest.
fn check_arm_payload(
    run: &CompareContext,
    manifest: &RunManifest,
    payload: &str,
) -> Result<(), StepError> {
    let arm = arm_of(payload, run.sync_config.remote_path.as_str()).ok_or_else(|| {
        StepError::Assertion(format!(
            "a workload invocation named no known arm: {payload}"
        ))
    })?;
    let identity = checked_identity(run, manifest, &arm)?;
    let environment = SourceEnvironment::from_identity(identity);
    let commit = environment.commit.as_deref().unwrap_or_default();
    let dirty = dirty_token(environment.dirty);
    let digest = environment.tree_digest.as_str();
    let expected = [
        ("MRIYA_SOURCE_COMMIT", commit),
        ("MRIYA_SOURCE_DIRTY", dirty),
        ("MRIYA_SOURCE_DIGEST", digest),
    ];
    if expected
        .iter()
        .all(|(name, value)| exports(payload, name, value))
    {
        return Ok(());
    }
    Err(StepError::Assertion(format!(
        "the {arm} workload did not export commit {commit}, dirty {dirty} and digest {digest}: {payload}"
    )))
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
    payloads
        .iter()
        .try_for_each(|payload| check_arm_payload(run, manifest, payload))
}
