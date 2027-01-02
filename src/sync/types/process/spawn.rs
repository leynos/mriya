//! Spawn preparation helpers for streaming children.

use std::{ffi::OsString, process::Command, time::Instant};

use super::SyncError;
#[cfg(unix)]
use crate::sync::registry::should_isolate_group;

/// Returns the completion nonce carried by a wrapped workload command.
///
/// Only a verified workload invocation carries the completion protocol; raw
/// SSH calls and readiness probes yield `None`, so their stderr is forwarded
/// unchanged.
pub(super) fn completion_nonce_from_args(args: &[OsString]) -> Option<String> {
    args.iter()
        .rev()
        .find_map(|arg| arg.to_str().and_then(crate::sync::extract_completion_nonce))
}

/// Returns an error when `deadline` has already passed.
pub(super) fn ensure_before_deadline(
    program: &str,
    deadline: Option<Instant>,
) -> Result<(), SyncError> {
    if deadline.is_some_and(|limit| Instant::now() >= limit) {
        return Err(SyncError::DeadlineExceeded {
            program: program.to_owned(),
            stop_note: String::new(),
        });
    }
    Ok(())
}

/// Requests a pidfd bound to the child at spawn on Linux.
///
/// Binding at spawn is what makes the pin race-free: a pidfd opened from a
/// numeric PID after spawn can name a replacement if the original child was
/// reaped and its PID reused first. Standard library spawn requests a pidfd
/// only when it can create one without that race; if none is available, the
/// registration refuses to signal and reports a survivor warning.
#[cfg(target_os = "linux")]
pub(super) fn request_spawn_pidfd(command: &mut Command) {
    use std::os::linux::process::CommandExt as _;

    command.create_pidfd(true);
}

/// Does nothing where pidfds do not exist; pinning is refused there.
#[cfg(not(target_os = "linux"))]
pub(super) fn request_spawn_pidfd(_command: &mut Command) {}

/// Moves `command` into its own process group when it must be stoppable.
///
/// A bounded command — and any command cancellation can reach — gets its own
/// process group, so stopping it also stops the descendants it started. A
/// command that inherits a terminal keeps the foreground group: moving it
/// would stop the command on `SIGTTIN` at its first read from standard input.
pub(super) fn isolate_process_group(command: &mut Command, deadline: Option<Instant>) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt as _;
        let isolate = deadline.is_some() || should_isolate_group();
        if isolate {
            command.process_group(0);
        }
        isolate
    }
    #[cfg(not(unix))]
    {
        let _ = (command, deadline);
        false
    }
}
