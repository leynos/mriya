//! BDD step definitions for cache-volume mounting and for the ordering of the
//! mount, cloud-init, sync, and remote command invocations.

use mriya::test_support::CommandInvocation;
use rstest_bdd_macros::{given, then};

use super::{
    bdd_steps::{StepError, context},
    test_helpers::{RunContext, RunContextResult},
};

/// Scripted exit status for an SSH mount command that fails outright, for
/// example because the mount point cannot be created.
const MOUNT_FAILURE_EXIT_CODE: i32 = 32;

// The mount SSH call runs before sync and the remote command, so its scripted
// response must be queued ahead of theirs.
#[given("the mount command succeeds")]
fn mount_command_succeeds(
    run_context_result: RunContextResult,
) -> Result<RunContextResult, StepError> {
    let run_context = run_context_result?;
    run_context.runner.push_success();
    Ok(Ok(run_context))
}

#[given("the mount command fails")]
fn mount_command_fails(
    run_context_result: RunContextResult,
) -> Result<RunContextResult, StepError> {
    let run_context = run_context_result?;
    run_context.runner.push_failure(MOUNT_FAILURE_EXIT_CODE);
    Ok(Ok(run_context))
}

#[given("the mount command fails over SSH with status \"255\"")]
fn mount_command_fails_over_ssh(
    run_context_result: RunContextResult,
) -> Result<RunContextResult, StepError> {
    let run_context = run_context_result?;
    run_context
        .runner
        .push_output(Some(255), "", "Connection reset by peer\n");
    Ok(Ok(run_context))
}

#[given("the mount command terminates without an exit status")]
fn mount_command_missing_status(
    run_context_result: RunContextResult,
) -> Result<RunContextResult, StepError> {
    let run_context = run_context_result?;
    run_context
        .runner
        .push_output(None, "", "kex_exchange_identification: connection closed\n");
    Ok(Ok(run_context))
}

#[given("the mount command cannot be started")]
fn mount_command_cannot_start(
    run_context_result: RunContextResult,
) -> Result<RunContextResult, StepError> {
    let run_context = run_context_result?;
    run_context
        .runner
        .push_error(mriya::sync::SyncError::Spawn {
            program: run_context.sync_config.ssh_bin.clone(),
            message: String::from("simulated spawn failure"),
        });
    Ok(Ok(run_context))
}

/// The cloud-init readiness command the run polls over SSH.
const CLOUD_INIT_COMMAND: &str = "sudo test -f /var/lib/cloud/instance/boot-finished";

/// Classification of a recorded runner invocation by its role in a run.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum InvocationRole {
    /// The authenticated SSH readiness probe.
    Probe,
    /// The cloud-init completion poll.
    CloudInit,
    /// The cache-volume mount command.
    Mount,
    /// The file-sync transfer.
    Rsync,
    /// An SSH call running the scenario's requested command.
    RemoteCommand,
    /// The best-effort cache release that precedes ownership-aware cleanup.
    CacheRelease,
    /// Any other SSH call.
    OtherSsh,
}

/// Returns the last argument, which is the remote payload for SSH calls.
pub(super) fn last_arg(invocation: &CommandInvocation) -> Option<String> {
    invocation
        .args
        .last()
        .map(|arg| arg.to_string_lossy().into_owned())
}

/// Classifies one invocation given the command the scenario requested.
///
/// The requested workload is matched first through its wrapping structure:
/// every remote workload is either `cd <path> && <command>` or the cache
/// routing preamble followed by that same wrapper. Matching the wrapper and
/// the exact requested command, rather than looking for a keyword inside it,
/// keeps a workload such as `echo boot-finished` or `umount /dev/vdb` from
/// being confused with an auxiliary SSH call. Auxiliary calls are then
/// recognized by their own complete payload structure.
pub(super) fn classify_invocation(
    invocation: &CommandInvocation,
    ssh_bin: &str,
    command: &str,
) -> InvocationRole {
    if invocation.program != ssh_bin {
        return InvocationRole::Rsync;
    }
    let Some(payload) = last_arg(invocation) else {
        return InvocationRole::OtherSsh;
    };
    if payload == "true" {
        return InvocationRole::Probe;
    }
    if payload == CLOUD_INIT_COMMAND {
        return InvocationRole::CloudInit;
    }
    if is_wrapped_remote_command(&payload, command) {
        return InvocationRole::RemoteCommand;
    }
    if is_mount_command(&payload) {
        return InvocationRole::Mount;
    }
    if is_cache_release_command(&payload) {
        return InvocationRole::CacheRelease;
    }
    InvocationRole::OtherSsh
}

/// Reports whether `payload` is the wrapper around the requested command.
///
/// The workload is wrapped in the completion protocol, whose inner command is
/// either a bare `cd <path> && <command>` or the cache routing preamble
/// followed by the same `cd` wrapper. Neither prefix can be produced by an
/// auxiliary call, so matching the prefix and exact command suffix identifies
/// the workload without inspecting its text.
fn is_wrapped_remote_command(payload: &str, command: &str) -> bool {
    let inner = completion_wrapped_command(payload).unwrap_or_else(|| payload.to_owned());
    inner.ends_with(&format!("&& {command}"))
        && (inner.starts_with("cd ") || inner.starts_with("if mountpoint -q "))
}

/// Extracts the shell command inside the verified completion wrapper.
///
/// Returns `None` for an unwrapped payload or a wrapper that does not carry
/// the completion record emitted after the workload exits.
fn completion_wrapped_command(payload: &str) -> Option<String> {
    let rest = payload.strip_prefix("sh -c ")?;
    if !rest.contains("mriya_status=$?; printf '\\n__MRIYA_COMPLETION__:") {
        return None;
    }
    decode_shell_word(rest)
}

/// Decodes one shell-escaped word at the start of `text`.
///
/// The completion wrapper places `;` directly after the escaped workload word,
/// so the parser stops at either whitespace or an unquoted shell separator
/// rather than running into the wrapper's remaining shell syntax.
fn decode_shell_word(text: &str) -> Option<String> {
    let mut decoded = String::new();
    let mut chars = text.chars().peekable();
    while let Some(character) = chars.next() {
        match character {
            ' ' | '\t' | '\n' | ';' => break,
            '\'' => {
                let quoted: String = chars.by_ref().take_while(|inner| *inner != '\'').collect();
                decoded.push_str(&quoted);
                let _closing = chars.next();
            }
            '\\' => decoded.push(chars.next()?),
            other => decoded.push(other),
        }
    }
    (!decoded.is_empty()).then_some(decoded)
}

/// Reports whether `payload` is the cache-mount command.
///
/// The production mount command starts with a mountpoint check whose
/// alternate branch creates the mount directory and mounts `/dev/vdb`, then
/// ends by exiting with the recorded status. Requiring those complete
/// structural parts avoids matching a workload that merely mentions
/// `mount /dev/vdb`.
fn is_mount_command(payload: &str) -> bool {
    payload.starts_with("if mountpoint -q ")
        && payload.contains("; then status=0; else sudo mkdir -p ")
        && payload.contains(" && sudo mount /dev/vdb ")
        && payload.ends_with("exit \"$status\"")
}

/// Reports whether `payload` is the cache-release command.
///
/// The complete payload is `sync; if mountpoint -q <path>; then sudo umount
/// <path>; fi`, so the structural prefix, the unmount clause, and the closing
/// `fi` must all be present.
fn is_cache_release_command(payload: &str) -> bool {
    payload.starts_with("sync; if mountpoint -q ")
        && payload.contains("; then sudo umount ")
        && payload.ends_with("; fi")
}

/// Reports whether this SSH invocation is a cloud-init readiness poll.
fn is_cloud_init_check(invocation: &CommandInvocation, ssh_bin: &str, command: &str) -> bool {
    classify_invocation(invocation, ssh_bin, command) == InvocationRole::CloudInit
}

/// Classifies every recorded invocation for the scenario's requested command.
///
/// Fails when the scenario never went through the `when` step, because without
/// a command there is no way to tell the remote call from a readiness poll and
/// any ordering assertion would be vacuous.
fn classify_invocations(run_context: &RunContext) -> Result<Vec<InvocationRole>, StepError> {
    let ssh_bin = run_context.sync_config.ssh_bin.as_str();
    let Some(command) = run_context.requested_command.as_deref() else {
        return Err(StepError::Assertion(String::from(
            "the scenario never requested a remote command",
        )));
    };
    Ok(run_context
        .runner
        .invocations()
        .iter()
        .map(|invocation| classify_invocation(invocation, ssh_bin, command))
        .collect())
}

#[then("the cache volume is mounted before files are synced")]
fn mount_precedes_sync(run_context_result: &RunContextResult) -> Result<(), StepError> {
    let roles = classify_invocations(context(run_context_result)?)?;
    if roles
        == [
            InvocationRole::Probe,
            InvocationRole::Mount,
            InvocationRole::Rsync,
            InvocationRole::RemoteCommand,
            InvocationRole::CacheRelease,
        ]
    {
        Ok(())
    } else {
        Err(StepError::Assertion(format!(
            "expected the probe, mount, rsync and requested remote command in that order, \
             got {roles:?}"
        )))
    }
}

#[then("files are still synced and the remote command still runs after the failed mount")]
fn sync_and_run_follow_failed_mount(
    run_context_result: &RunContextResult,
) -> Result<(), StepError> {
    let roles = classify_invocations(context(run_context_result)?)?;
    // The probe authenticates first and the mount runs second, so the mount's
    // scripted failure cannot be mistaken for the sync's. Without this, a run
    // that skipped the mount entirely would satisfy the ordering assertion
    // with the failure going to rsync.
    if roles.first() != Some(&InvocationRole::Probe) || roles.get(1) != Some(&InvocationRole::Mount)
    {
        return Err(StepError::Assertion(format!(
            "expected the probe and then the failed mount, got {roles:?}"
        )));
    }
    mount_precedes_sync(run_context_result)
}

#[then("the SSH invocations run two authentication probes before mounting")]
fn authentication_probes_precede_mount(
    run_context_result: &RunContextResult,
) -> Result<(), StepError> {
    let roles = classify_invocations(context(run_context_result)?)?;
    if roles
        == [
            InvocationRole::Probe,
            InvocationRole::Probe,
            InvocationRole::Probe,
            InvocationRole::Mount,
            InvocationRole::Rsync,
            InvocationRole::RemoteCommand,
            InvocationRole::CacheRelease,
        ]
    {
        Ok(())
    } else {
        Err(StepError::Assertion(format!(
            "expected two failed probes, a successful probe, then mount, rsync and the \
             requested remote command, got {roles:?}"
        )))
    }
}

#[then("no files are synced and no remote command runs")]
fn no_sync_or_remote_work(run_context_result: &RunContextResult) -> Result<(), StepError> {
    let roles = classify_invocations(context(run_context_result)?)?;
    let ran_remote_work = roles
        .iter()
        .any(|role| matches!(role, InvocationRole::Rsync | InvocationRole::RemoteCommand));
    if ran_remote_work {
        return Err(StepError::Assertion(format!(
            "expected no sync or remote command, got {roles:?}"
        )));
    }
    Ok(())
}

#[then("cloud-init readiness is checked before executing the remote command")]
fn cloud_init_checked_before_remote_command(
    run_context_result: &RunContextResult,
) -> Result<(), StepError> {
    let run_context = context(run_context_result)?;
    let ssh_bin = run_context.sync_config.ssh_bin.as_str();
    let ssh_invocations = run_context
        .runner
        .invocations()
        .into_iter()
        .filter(|invocation| invocation.program == ssh_bin)
        .collect::<Vec<_>>();

    if ssh_invocations.len() < 2 {
        return Err(StepError::Assertion(format!(
            "expected at least 2 ssh invocations, got {}",
            ssh_invocations.len()
        )));
    }

    // The workload is the last call that is neither a readiness poll nor the
    // cache release. Classifying it by its payload, rather than by position
    // alone, fails a run that ends on a poll or a mount instead of the command
    // the scenario requested.
    let Some(command) = run_context.requested_command.as_deref() else {
        return Err(StepError::Assertion(String::from(
            "the scenario never requested a remote command",
        )));
    };
    let cloud_init_index = ssh_invocations
        .iter()
        .position(|invocation| is_cloud_init_check(invocation, ssh_bin, command));
    let Some((last_index, last_role)) = ssh_invocations
        .iter()
        .enumerate()
        .map(|(index, invocation)| (index, classify_invocation(invocation, ssh_bin, command)))
        .rfind(|(_, role)| *role == InvocationRole::RemoteCommand)
    else {
        return Err(StepError::Assertion(String::from(
            "missing the requested remote command",
        )));
    };

    match cloud_init_index {
        Some(check_index) if check_index < last_index => Ok(()),
        Some(_) => Err(StepError::Assertion(format!(
            "expected the cloud-init check before the remote command, got {last_role:?} last"
        ))),
        None => Err(StepError::Assertion(String::from(
            "missing cloud-init readiness check invocation",
        ))),
    }
}
