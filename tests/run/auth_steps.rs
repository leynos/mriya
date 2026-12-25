//! BDD steps for authenticated SSH readiness and cache mount failures.
//!
//! These steps queue scripted SSH outcomes, so they record what the
//! orchestrator asked for rather than reaching a host. The readiness steps
//! prepend failures ahead of the fixture's successful probe; the mount steps
//! queue an outcome in its natural position after that probe.

use std::time::Duration;

use mriya::AccessReadiness;
use rstest_bdd_macros::{given, then};

use super::{
    bdd_steps::{StepError, assert_failure_contains, context},
    test_helpers::{RunContextResult, RunFailureKind, RunResult},
};

#[given("a short SSH readiness policy")]
fn short_ssh_readiness_policy(
    run_context_result: RunContextResult,
) -> Result<RunContextResult, StepError> {
    let mut run_context = run_context_result?;
    // A 20 ms budget gives up after one probe and a pause that cannot outlive
    // the budget, so the scenario stays fast while still exercising the gate.
    run_context.access_readiness = Some(AccessReadiness::new(Duration::from_millis(20)));
    Ok(Ok(run_context))
}

#[given("a readiness policy with a short retry interval")]
fn retry_ssh_readiness_policy(
    run_context_result: RunContextResult,
) -> Result<RunContextResult, StepError> {
    let mut run_context = run_context_result?;
    // The adapter probes every five seconds, so a 15 s budget permits the two
    // queued failures and then the success at about ten seconds. Unlike the
    // timeout scenario, this budget must not expire before that success.
    run_context.access_readiness = Some(AccessReadiness::new(Duration::from_secs(15)));
    Ok(Ok(run_context))
}

#[given("SSH authentication fails twice before it succeeds")]
fn ssh_authentication_fails_twice(
    run_context_result: RunContextResult,
) -> Result<RunContextResult, StepError> {
    let run_context = run_context_result?;
    // The fixture already queued a successful probe. Prepend two failures so
    // the gate sees 255, 255, then success, exactly as a host that opens its
    // port before its key is installed does.
    run_context.runner.push_front_exit_code(255);
    run_context.runner.push_front_exit_code(255);
    Ok(Ok(run_context))
}

#[given("SSH authentication always fails")]
fn ssh_authentication_always_fails(
    run_context_result: RunContextResult,
) -> Result<RunContextResult, StepError> {
    let run_context = run_context_result?;
    // More failures than the short policy's budget can consume, placed before
    // the fixture's success so the gate never reaches it.
    const FAILURES: u32 = 64;
    for _ in 0..FAILURES {
        run_context.runner.push_front_exit_code(255);
    }
    Ok(Ok(run_context))
}

#[given("SSH authentication is refused with a publickey denial")]
fn ssh_authentication_publickey_denied(
    run_context_result: RunContextResult,
) -> Result<RunContextResult, StepError> {
    let run_context = run_context_result?;
    const FAILURES: u32 = 64;
    for _ in 0..FAILURES {
        run_context
            .runner
            .push_front_output(Some(255), "", "Permission denied (publickey).\n");
    }
    Ok(Ok(run_context))
}

#[given("SSH authentication fails with a connection refusal")]
fn ssh_authentication_connection_refused(
    run_context_result: RunContextResult,
) -> Result<RunContextResult, StepError> {
    let run_context = run_context_result?;
    const FAILURES: u32 = 64;
    for _ in 0..FAILURES {
        run_context.runner.push_front_output(
            Some(255),
            "",
            "ssh: connect to host 127.0.0.1 port 22: Connection refused\n",
        );
    }
    Ok(Ok(run_context))
}

#[then("the run error is an SSH readiness failure")]
fn ssh_readiness_failure(run_context_result: &RunContextResult) -> Result<(), StepError> {
    assert_failure_kind(run_context_result, RunFailureKind::SshReadiness)
}

#[then("the run error is a cache mount failure")]
fn cache_mount_failure(run_context_result: &RunContextResult) -> Result<(), StepError> {
    assert_failure_kind(run_context_result, RunFailureKind::CacheMount)
}

#[then("the run error is a mount failure")]
fn mount_failure(run_context_result: &RunContextResult) -> Result<(), StepError> {
    assert_failure_kind(run_context_result, RunFailureKind::Mount)
}

#[then("the run error is a backend readiness failure")]
fn backend_readiness_failure(run_context_result: &RunContextResult) -> Result<(), StepError> {
    assert_failure_kind(run_context_result, RunFailureKind::Wait)
}

/// Asserts that the recorded outcome failed for `expected` rather than another
/// reason, naming the actual kind when it did not.
fn assert_failure_kind(
    run_context_result: &RunContextResult,
    expected: RunFailureKind,
) -> Result<(), StepError> {
    let run_context = context(run_context_result)?;
    let Some(result) = &run_context.outcome else {
        return Err(StepError::Assertion(String::from("missing outcome")));
    };

    match result {
        RunResult::Failure(failure) if failure.kind == expected => Ok(()),
        RunResult::Failure(failure) => Err(StepError::Assertion(format!(
            "expected {expected:?}, got {kind:?}: {message}",
            kind = failure.kind,
            message = failure.message
        ))),
        RunResult::Success(_) => Err(StepError::Assertion(String::from(
            "expected failure, got success",
        ))),
    }
}

#[then("the run error names the configured user and identity")]
fn ssh_readiness_names_user_and_identity(
    run_context_result: &RunContextResult,
) -> Result<(), StepError> {
    let run_context = context(run_context_result)?;
    let user = run_context.sync_config.ssh_user.as_str();
    assert_failure_contains(run_context, &format!("{user}@"))?;
    // The shared sync fixture configures ~/.ssh/id_ed25519; the diagnostic
    // must name the identity it tried rather than leaving it implicit.
    assert_failure_contains(run_context, ".ssh/id_ed25519")?;
    // Both the configured path and the default description end in
    // `id_ed25519`, so the negative assertion is what proves the configured
    // identity was used rather than the fallback text.
    let Some(result) = &run_context.outcome else {
        return Err(StepError::Assertion(String::from("missing outcome")));
    };
    if let RunResult::Failure(failure) = result
        && failure.message.contains("the default SSH identities")
    {
        return Err(StepError::Assertion(format!(
            "the configured identity must not be described as the default: {}",
            failure.message
        )));
    }
    Ok(())
}

#[then("the run error names the mount destination")]
fn cache_mount_names_destination(run_context_result: &RunContextResult) -> Result<(), StepError> {
    let run_context = context(run_context_result)?;
    let user = run_context.sync_config.ssh_user.as_str();
    assert_failure_contains(run_context, &format!("{user}@127.0.0.1:22"))
}

#[then("no cache mount is attempted")]
fn no_cache_mount(run_context_result: &RunContextResult) -> Result<(), StepError> {
    let run_context = context(run_context_result)?;
    let ssh_bin = run_context.sync_config.ssh_bin.as_str();
    let mount_attempted = run_context.runner.invocations().iter().any(|invocation| {
        invocation.program == ssh_bin
            && invocation
                .args
                .last()
                .is_some_and(|arg| arg.to_string_lossy().contains("mount /dev/vdb"))
    });

    if mount_attempted {
        return Err(StepError::Assertion(String::from(
            "the cache mount must not run once readiness fails",
        )));
    }
    Ok(())
}

#[then("the run error gives authentication guidance")]
fn ssh_readiness_gives_guidance(run_context_result: &RunContextResult) -> Result<(), StepError> {
    let run_context = context(run_context_result)?;
    for fragment in [
        "Permission denied (publickey",
        "matching private key is available locally",
        "MRIYA_SYNC_SSH_ACCESS=ephemeral",
        "check `ssh_user`",
        "restricted API key cannot list or add project keys",
    ] {
        assert_failure_contains(run_context, fragment)?;
    }
    Ok(())
}

#[then("the run error classifies the probe as a connection failure")]
fn ssh_readiness_connection_failure(
    run_context_result: &RunContextResult,
) -> Result<(), StepError> {
    let run_context = context(run_context_result)?;
    assert_failure_contains(run_context, "SSH could not connect to the instance")?;
    assert_failure_contains(run_context, "Connection refused")
}
