//! Process-backed command execution and its polling helpers.
//!
//! The stream-forwarding machinery lives in [`forwarding`] and the rules for
//! composing a finished child's status with its captured streams live in
//! [`result`], so this module stays focused on spawning, bounding and stopping
//! the child process.

use std::{
    ffi::OsString,
    process::{Child, Command, Output, Stdio},
    time::Instant,
};

use super::{command::CommandRunner, destination::CommandOutput};
use crate::sync::SyncError;

mod forwarding;
mod group_stop;
mod result;

#[cfg(test)]
pub(super) use result::collect_output;
pub(super) use result::{RunResultParts, compose_run_result};
#[cfg(test)]
mod process_tests;
#[cfg(all(test, unix))]
mod signal_tests;

#[cfg(test)]
pub(super) use forwarding::wait_for_forwarder;
pub(super) use forwarding::{ForwarderWait, forward_stream, join_forwarder};
#[cfg(unix)]
pub(in crate::sync) use group_stop::GROUP_UNREAPED_WARNING;
#[cfg(all(test, unix))]
pub(in crate::sync) use group_stop::stop_tree;
pub(in crate::sync) use group_stop::{LEADER_IDENTITY_LOST_WARNING, StopOutcome, kill_tree};

mod streaming;

pub(super) use streaming::{
    DEADLINE_POLL_INTERVAL,
    StreamOptions,
    completed_in_time,
    run_streaming,
};
#[cfg(test)]
pub(super) use streaming::{StreamingRequest, run_streaming_with_stop};

/// Real command runner that shells out to the host operating system.
#[derive(Clone, Debug, Default)]
pub struct ProcessCommandRunner;

impl ProcessCommandRunner {
    /// Runs one captured child with `removed` deleted from its environment.
    fn capture(
        program: &str,
        args: &[OsString],
        removed: &[&str],
    ) -> Result<CommandOutput, SyncError> {
        let mut command = Command::new(program);
        command
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        for name in removed {
            command.env_remove(name);
        }
        let output = run_captured(program, &mut command, wait_for_output)?;

        Ok(CommandOutput {
            code: output.status.code(),
            stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
        })
    }

    /// Runs one bounded child with forward and environment options.
    fn run_bounded(
        program: &str,
        args: &[OsString],
        deadline: Instant,
        forward: bool,
    ) -> Result<CommandOutput, SyncError> {
        run_streaming(
            program,
            args,
            StreamOptions {
                deadline: Some(deadline),
                scope: None,
                forward,
                removed_env: &[],
                isolate_process_group: true,
            },
        )
    }
}

impl CommandRunner for ProcessCommandRunner {
    fn run(&self, program: &str, args: &[OsString]) -> Result<CommandOutput, SyncError> {
        Self::capture(program, args, &[])
    }

    fn run_with_env(
        &self,
        program: &str,
        args: &[OsString],
        removed: &[&str],
    ) -> Result<CommandOutput, SyncError> {
        Self::capture(program, args, removed)
    }

    /// A bounded call uses the same streaming, process-group machinery as
    /// `StreamingCommandRunner`, so the child's output is forwarded while it
    /// runs and the whole group is stopped at the deadline.
    fn run_until(
        &self,
        program: &str,
        args: &[OsString],
        deadline: Instant,
    ) -> Result<CommandOutput, SyncError> {
        Self::run_bounded(program, args, deadline, true)
    }

    /// A captured bounded call keeps the same bound while staying quiet.
    fn run_captured_until(
        &self,
        program: &str,
        args: &[OsString],
        deadline: Instant,
    ) -> Result<CommandOutput, SyncError> {
        Self::run_bounded(program, args, deadline, false)
    }

    fn supports_deadlines(&self) -> bool { true }
}

/// Runs a captured command, classifying only a start failure as
/// [`SyncError::Spawn`].
///
/// `Command::output()` can fail while reading the child's streams or waiting
/// for it after the child has already started. Only [`Command::spawn`]
/// proves that no process ran, so the wait step is supplied separately and
/// its failure is reported with [`SyncError::Wait`]. The wait parameter is a
/// seam so tests can exercise a post-start failure without relying on an
/// operating-system wait error.
fn run_captured(
    program: &str,
    command: &mut Command,
    wait: impl FnOnce(&str, Child) -> Result<Output, SyncError>,
) -> Result<Output, SyncError> {
    let child = command.spawn().map_err(|err| spawn_error(program, &err))?;
    wait(program, child)
}

/// Waits for a started child and captures its output streams.
fn wait_for_output(program: &str, child: Child) -> Result<Output, SyncError> {
    child
        .wait_with_output()
        .map_err(|err| wait_error(program, &err))
}

/// Builds the error a failed spawn reports.
fn spawn_error(program: &str, err: &std::io::Error) -> SyncError {
    SyncError::Spawn {
        program: program.to_owned(),
        message: err.to_string(),
    }
}

/// Builds the error a failed wait for a started child reports.
fn wait_error(program: &str, err: &std::io::Error) -> SyncError {
    wait_error_with_note(program, err, String::new())
}

/// Builds the error a failed wait reports, keeping the original wait failure
/// and any survivor warning from the registry.
fn wait_error_with_note(program: &str, err: &std::io::Error, stop_note: String) -> SyncError {
    SyncError::Wait {
        program: program.to_owned(),
        message: err.to_string(),
        stop_note,
    }
}
