//! Deadline-bounded command execution.
//!
//! The deadline runner stops a child and its process group once the absolute
//! bound passes, while streaming its output when forwarding is enabled.

use std::{
    ffi::OsString,
    process::{Command, Stdio},
    time::Instant,
};

use mriya_process_group::SignallableGroup;

use super::{
    CommandOutput,
    CommandRunner,
    streaming::{
        collect_output,
        forward_stream,
        forwarder_note,
        join_streams,
        with_forwarder_cleanup,
    },
    waiter::wait_bounded,
};
use crate::sync::SyncError;

/// Command runner that kills any child which outlives an absolute deadline.
///
/// The benchmark campaign uses this so a stalled `ssh` or `rsync` cannot hold
/// an attempt open past the lifetime its operator declared. The bound is
/// absolute rather than per call: every command the attempt runs shares the
/// deadline, so preparation, probes, synchronization and the workload together
/// cannot exceed it.
#[derive(Clone, Debug)]
pub struct DeadlineCommandRunner {
    /// Absolute time by which every child must finish.
    deadline: Instant,
    /// Whether children are placed in their own process group.
    isolate_process_group: bool,
}

impl DeadlineCommandRunner {
    /// Creates a runner whose children must finish before `deadline`.
    #[must_use]
    pub const fn new(deadline: Instant) -> Self {
        Self {
            deadline,
            isolate_process_group: true,
        }
    }

    /// Selects whether children get their own process group.
    ///
    /// Isolation lets the deadline stop every descendant, but it also takes
    /// the child out of the terminal's foreground group. An interactive SSH
    /// session that reads `/dev/tty`, such as a passphrase prompt, is then
    /// stopped with `SIGTTIN`; a caller that wants interactive authentication
    /// disables isolation and keeps only the direct-child bound.
    #[must_use]
    pub const fn with_process_group_isolation(mut self, isolate: bool) -> Self {
        self.isolate_process_group = isolate;
        self
    }
}

impl DeadlineCommandRunner {
    /// Runs one child under `bound`'s deadline and stream policy.
    fn execute_at(
        &self,
        program: &str,
        args: &[OsString],
        bound: RunBound<'_>,
    ) -> Result<CommandOutput, SyncError> {
        run_streaming(
            program,
            args,
            StreamOptions {
                deadline: Some(bound.deadline),
                forward: bound.policy.forward,
                removed_env: bound.policy.removed_env,
                isolate_process_group: self.isolate_process_group,
            },
        )
    }
}

/// One call's stream policy and optional caller-supplied bound.
#[derive(Clone, Copy)]
struct RunRequest<'a> {
    /// Output forwarding and environment policy.
    policy: RunPolicy<'a>,
    /// Caller-supplied bound; `None` keeps only the runner's own deadline.
    deadline: Option<Instant>,
}

impl<'a> RunRequest<'a> {
    /// Forwards output with no caller-supplied bound.
    const fn forwarding() -> Self {
        Self {
            policy: RunPolicy::forwarding(),
            deadline: None,
        }
    }

    /// Captures output with no caller-supplied bound.
    const fn capturing() -> Self {
        Self {
            policy: RunPolicy::capturing(),
            deadline: None,
        }
    }

    /// Forwards output, removing `removed` from the child's environment.
    const fn forwarding_without(removed: &'a [&'a str]) -> Self {
        Self {
            policy: RunPolicy::forwarding_without(removed),
            deadline: None,
        }
    }

    /// Captures output, removing `removed` from the child's environment.
    const fn capturing_without(removed: &'a [&'a str]) -> Self {
        Self {
            policy: RunPolicy::capturing_without(removed),
            deadline: None,
        }
    }

    /// Forwards output, bounded by `deadline` as well as the runner's own.
    const fn forwarding_until(deadline: Instant) -> Self {
        Self {
            policy: RunPolicy::forwarding(),
            deadline: Some(deadline),
        }
    }

    /// Captures output, bounded by `deadline` as well as the runner's own.
    const fn capturing_until(deadline: Instant) -> Self {
        Self {
            policy: RunPolicy::capturing(),
            deadline: Some(deadline),
        }
    }
}

/// The stream policy and absolute deadline of one bounded run.
#[derive(Clone, Copy)]
struct RunBound<'a> {
    /// Output forwarding and environment policy.
    policy: RunPolicy<'a>,
    /// Absolute time by which the child must finish.
    deadline: Instant,
}

/// The stream policy of one call, without the runner's own deadline.
#[derive(Clone, Copy)]
struct RunPolicy<'a> {
    /// Whether to forward captured bytes to this process's streams.
    forward: bool,
    /// Environment variables removed from the child.
    removed_env: &'a [&'a str],
}

impl<'a> RunPolicy<'a> {
    /// Forwards output and removes nothing from the child's environment.
    const fn forwarding() -> Self {
        Self {
            forward: true,
            removed_env: &[],
        }
    }

    /// Captures output and removes nothing from the child's environment.
    const fn capturing() -> Self {
        Self {
            forward: false,
            removed_env: &[],
        }
    }

    /// Forwards output after removing `removed` from the child's environment.
    const fn forwarding_without(removed: &'a [&'a str]) -> Self {
        Self {
            forward: true,
            removed_env: removed,
        }
    }

    /// Captures output after removing `removed` from the child's environment.
    const fn capturing_without(removed: &'a [&'a str]) -> Self {
        Self {
            forward: false,
            removed_env: removed,
        }
    }
}

impl DeadlineCommandRunner {
    /// Runs one child with `policy`, keeping the earlier of this runner's own
    /// deadline and `deadline` when one is supplied.
    ///
    /// The four trait entry points differ only in their stream policy and
    /// whether a caller-supplied bound applies; routing them all through this
    /// one method keeps that rule in a single place.
    fn run_policy(
        &self,
        program: &str,
        args: &[OsString],
        request: RunRequest<'_>,
    ) -> Result<CommandOutput, SyncError> {
        let deadline = request
            .deadline
            .map_or(self.deadline, |supplied| self.deadline.min(supplied));
        self.execute_at(
            program,
            args,
            RunBound {
                policy: request.policy,
                deadline,
            },
        )
    }
}

impl CommandRunner for DeadlineCommandRunner {
    fn run(&self, program: &str, args: &[OsString]) -> Result<CommandOutput, SyncError> {
        self.run_policy(program, args, RunRequest::forwarding())
    }

    fn run_captured(&self, program: &str, args: &[OsString]) -> Result<CommandOutput, SyncError> {
        self.run_policy(program, args, RunRequest::capturing())
    }

    fn run_with_env(
        &self,
        program: &str,
        args: &[OsString],
        removed: &[&str],
    ) -> Result<CommandOutput, SyncError> {
        self.run_policy(program, args, RunRequest::forwarding_without(removed))
    }

    fn run_captured_with_env(
        &self,
        program: &str,
        args: &[OsString],
        removed: &[&str],
    ) -> Result<CommandOutput, SyncError> {
        self.run_policy(program, args, RunRequest::capturing_without(removed))
    }

    fn run_until(
        &self,
        program: &str,
        args: &[OsString],
        deadline: Instant,
    ) -> Result<CommandOutput, SyncError> {
        self.run_policy(program, args, RunRequest::forwarding_until(deadline))
    }

    fn run_captured_until(
        &self,
        program: &str,
        args: &[OsString],
        deadline: Instant,
    ) -> Result<CommandOutput, SyncError> {
        self.run_policy(program, args, RunRequest::capturing_until(deadline))
    }
}

/// Runs a child, forwarding its streams, and waits for it.
///
/// With a deadline, the child is killed once the deadline passes, so the wait
/// cannot outlive the caller's budget even when the child never exits. The
/// bound is checked before spawning as well, so a phase that has already spent
/// its budget starts no process at all.
/// The optional bounds and forwarding policy of one streamed command.
#[derive(Clone, Copy)]
pub(super) struct StreamOptions<'a> {
    /// Absolute deadline, when one applies.
    pub(super) deadline: Option<Instant>,
    /// Whether to forward captured bytes to this process's streams.
    pub(super) forward: bool,
    /// Environment variables removed from the child.
    pub(super) removed_env: &'a [&'a str],
    /// Whether the child gets its own process group.
    pub(super) isolate_process_group: bool,
}

/// Runs one child with the supplied deadline, forwarding and environment.
pub(super) fn run_streaming(
    program: &str,
    args: &[OsString],
    options: StreamOptions<'_>,
) -> Result<CommandOutput, SyncError> {
    let StreamOptions {
        deadline,
        forward,
        removed_env,
        isolate_process_group,
    } = options;
    if deadline.is_some_and(|limit| Instant::now() >= limit) {
        return Err(SyncError::DeadlineExceeded {
            program: program.to_owned(),
            stop_note: String::new(),
        });
    }
    let mut command = Command::new(program);
    command
        .args(args)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    for name in removed_env {
        command.env_remove(name);
    }
    // A bounded command gets its own process group, so a timeout can stop the
    // descendants it started rather than only the direct child. Interactive
    // sessions keep the foreground group so SSH can read the terminal. Only
    // Unix creates the group, so only Unix may signal one.
    let isolated = deadline.is_some() && isolate_process_group && cfg!(unix);
    #[cfg(unix)]
    if isolated {
        use std::os::unix::process::CommandExt as _;
        command.process_group(0);
    }
    let mut child = command.spawn().map_err(|err| spawn_error(program, &err))?;
    let group = group_for_child(child.id(), isolated);

    let stdout_handle = child
        .stdout
        .take()
        .map(|stdout| forward_stream(stdout, false, program, forward));
    let stderr_handle = child
        .stderr
        .take()
        .map(|stderr| forward_stream(stderr, true, program, forward));

    let status = if let Some(limit) = deadline {
        wait_bounded(child, limit, program, group)
    } else {
        child.wait().map_err(|err| spawn_error(program, &err))
    };

    let (stdout, stderr) = join_streams(program, deadline, stdout_handle, stderr_handle);

    // Merge both forwarders' cleanup notes even when the child itself failed:
    // a detached stream may still have a descendant holding the other pipe.
    match status {
        Err(err) => Err(with_forwarder_cleanup(
            err,
            [forwarder_note(&stdout), forwarder_note(&stderr)],
        )),
        Ok(exit_status) => collect_output(exit_status.code(), stdout, stderr),
    }
}

/// Admits the child's own group ID when it is safe to signal.
///
/// Isolation makes the child the leader of a new group, so its own ID names
/// the group. The guard is applied before any signal can be sent: a refused
/// ID yields no group, and the direct child is still stopped by `Child::kill`.
fn group_for_child(child_id: u32, isolated: bool) -> Option<SignallableGroup> {
    isolated.then_some(child_id).and_then(SignallableGroup::new)
}

/// Builds the error a failed spawn or wait reports.
fn spawn_error(program: &str, err: &std::io::Error) -> SyncError {
    SyncError::Spawn {
        program: program.to_owned(),
        message: err.to_string(),
    }
}

#[cfg(test)]
mod tests {
    //! Admission of a spawned child's process-group ID.

    use rstest::rstest;

    use super::group_for_child;

    /// Isolation admits the child's own group.
    #[test]
    fn isolation_admits_the_child_process_group() {
        let group = group_for_child(4_242, true).expect("an ordinary group ID");

        assert_eq!(group.get(), 4_242);
    }

    /// Without isolation no group exists, so none may be signalled.
    #[test]
    fn without_isolation_no_group_is_admitted() {
        assert!(
            group_for_child(4_242, false).is_none(),
            "a child outside a group of its own must not be signalled by group"
        );
    }

    /// A refused ID never becomes a group, even when isolation was requested.
    #[rstest]
    #[case::own_group(0)]
    #[case::every_process(1)]
    #[case::first_wrapping(2_147_483_648)]
    #[case::wraps_to_minus_one(u32::MAX)]
    fn a_refused_id_yields_no_group(#[case] child_id: u32) {
        assert!(
            group_for_child(child_id, true).is_none(),
            "{child_id} must not become a signallable group"
        );
    }
}
