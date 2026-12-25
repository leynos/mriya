//! Scripted guest replies for the comparison runner double.
//!
//! Separated from [`super::test_doubles::RecordingRunner`] so the runner's
//! state and ordering stay readable. Each helper matches the SSH payload it
//! answers, so a workload or realpath call cannot consume another call's
//! scripted reply.

use std::{cell::RefCell, collections::VecDeque, ffi::OsString};

use mriya::sync::{CommandOutput, SyncError};

use super::guest_markers::Marker;

/// A scripted reply for a guest `realpath` call.
#[derive(Clone, Debug)]
pub(super) enum RealpathReply {
    /// Return this command output.
    Output(CommandOutput),
    /// Report that the guest wrapper stopped `realpath` at the deadline.
    DeadlineStop,
}

/// A scripted reply for the per-arm target preparation call.
#[derive(Clone, Copy, Debug)]
pub(super) enum ArmTargetsReply {
    /// Fail to start the SSH client.
    Spawn,
    /// Report a non-zero SSH exit status.
    Exit(i32),
    /// Report that the guest wrapper could not run the command.
    WrapperFailed,
    /// Report that the guest wrapper stopped the command at the deadline.
    DeadlineExceeded,
}

/// Returns the scripted `realpath` reply, when one is pending.
pub(super) fn scripted_realpath_reply(
    replies: &RefCell<VecDeque<RealpathReply>>,
    program: &str,
    args: &[OsString],
) -> Option<RealpathReply> {
    if !is_realpath_call(program, args) {
        return None;
    }
    replies.borrow_mut().pop_front()
}

/// Returns a default `realpath` reply echoing the requested operands.
///
/// Comparisons resolve their arm destinations even without a cache volume. A
/// scenario that does not script a reply expects distinct, unchanged paths,
/// which is what the guest `realpath` reports for them.
pub(super) fn default_realpath_reply(program: &str, args: &[OsString]) -> Option<CommandOutput> {
    if !is_realpath_call(program, args) {
        return None;
    }
    let payload = args.last()?.to_string_lossy().into_owned();
    let operands = realpath_operands(&payload);
    let stdout = if operands.is_empty() {
        String::new()
    } else {
        format!("{}\0", operands.join("\0"))
    };
    Some(CommandOutput {
        code: Some(0),
        stdout,
        stderr: String::new(),
    })
}

/// Reports whether the call is a guest `realpath` invocation.
fn is_realpath_call(program: &str, args: &[OsString]) -> bool {
    program == "ssh"
        && args
            .last()
            .is_some_and(|arg| arg.to_string_lossy().contains("realpath -m -z --"))
}

/// Extracts the operand paths from a guest `realpath` payload.
fn realpath_operands(payload: &str) -> Vec<String> {
    const PREFIX: &str = "realpath -m -z -- ";
    let Some(start) = payload.find(PREFIX) else {
        return Vec::new();
    };
    // A bounded wrapper embeds the command as one single-quoted shell word, so
    // the closing quote ends the command text.
    let tail = payload.get(start + PREFIX.len()..).unwrap_or_default();
    let command_tail = tail.split_once('\'').map_or(tail, |(before, _)| before);
    command_tail
        .split_whitespace()
        .map(|token| token.trim_matches('\'').to_owned())
        .filter(|token| !token.is_empty())
        .collect()
}

/// Returns the scripted arm-target preparation reply, when one applies.
pub(super) fn scripted_arm_targets_reply(
    reply: &RefCell<Option<ArmTargetsReply>>,
    program: &str,
    args: &[OsString],
) -> Option<Result<CommandOutput, SyncError>> {
    if !is_arm_targets_call(program, args) {
        return None;
    }
    let payload = args.last()?.to_string_lossy().into_owned();
    let armed = (*reply.borrow())?;
    Some(match armed {
        ArmTargetsReply::Spawn => Err(SyncError::Spawn {
            program: program.to_owned(),
            message: String::from("simulated SSH spawn failure"),
        }),
        ArmTargetsReply::Exit(code) => Ok(CommandOutput {
            code: Some(code),
            stdout: String::new(),
            stderr: String::from("ssh: connect to host 127.0.0.1 port 22: Connection refused\n"),
        }),
        ArmTargetsReply::WrapperFailed => Ok(CommandOutput {
            code: Some(252),
            stdout: String::new(),
            stderr: Marker::Wrapper.extract(&payload),
        }),
        ArmTargetsReply::DeadlineExceeded => Ok(CommandOutput {
            code: Some(251),
            stdout: String::new(),
            stderr: Marker::Lifetime.extract(&payload),
        }),
    })
}

/// Reports whether the call invokes the per-arm target preparation command.
pub(super) fn is_arm_targets_call(program: &str, args: &[OsString]) -> bool {
    program == "ssh"
        && args
            .last()
            .is_some_and(|arg| arg.to_string_lossy().contains("sudo chown"))
}
