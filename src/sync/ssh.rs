//! SSH invocation helpers and the bounded raw-command entry points.
//!
//! Every SSH call funnels through [`Syncer::run_ssh`], which owns argument
//! construction, identity expansion and the optional deadline. The readiness
//! probe injects its environment; the public entry points use `DefaultEnv`.

use std::time::{Duration, Instant};

use mockable::{DefaultEnv, Env};

use super::{
    CacheMountOutcome,
    CommandRunner,
    RemoteCommandOutput,
    SyncError,
    Syncer,
    mount_cache_command,
    remote_command::{CacheReleaseError, release_cache_command, remote_status_detail},
    workload::local_stop_error,
};
use crate::{
    backend::InstanceNetworking,
    run_control::{RunControl, StopReason},
};

/// Longest the cache release may take before its SSH child is terminated.
const CACHE_RELEASE_TIMEOUT: Duration = Duration::from_secs(60);

/// A remote command and the absolute deadline that bounds it.
///
/// Grouped so the bounded env-accepting entry point stays within the argument
/// budget while stating both parts of the call it wraps.
pub struct BoundedRemoteCommand<'a> {
    /// Command passed verbatim to the remote shell.
    pub command: &'a str,
    /// Absolute time by which the child must finish.
    pub deadline: Instant,
}

/// One cache-release call: target, teardown budget, and optional tracking.
pub(crate) struct CacheReleaseCall<'a> {
    /// Target instance networking.
    pub(crate) networking: &'a InstanceNetworking,
    /// Teardown budget that may tighten the release deadline.
    pub(crate) teardown_deadline: Option<Instant>,
    /// Shared control whose active registration tracks the release child.
    pub(crate) control: Option<&'a RunControl>,
}

/// One SSH invocation: where it goes, what it runs, and how it is bounded.
pub(super) struct SshCall<'a> {
    /// Destination the call targets.
    pub(super) networking: &'a InstanceNetworking,
    /// Command passed verbatim to the remote shell.
    pub(super) command: &'a str,
    /// Absolute deadline for the child; `None` lets it finish on its own.
    pub(super) deadline: Option<Instant>,
    /// Optional control whose active group tracks the child for forced exit.
    ///
    /// Teardown commands publish their child here so a second signal can stop
    /// the pinned SSH process group. The control's recorded stop never cancels
    /// the call, preserving immunity to the first signal.
    pub(super) track: Option<&'a RunControl>,
}

impl<'a> SshCall<'a> {
    /// Builds one SSH invocation from its destination, command, and bound.
    pub(super) const fn new(
        networking: &'a InstanceNetworking,
        command: &'a str,
        deadline: Option<Instant>,
    ) -> Self {
        Self {
            networking,
            command,
            deadline,
            track: None,
        }
    }

    /// Attaches a run control that tracks the child for forced exit.
    pub(super) const fn tracking(mut self, control: Option<&'a RunControl>) -> Self {
        self.track = control;
        self
    }
}

impl<R: CommandRunner> Syncer<R> {
    /// Executes `remote_command` over SSH without applying the working
    /// directory prefix or cache routing preamble.
    ///
    /// # Errors
    ///
    /// Propagates any failure to spawn or execute the SSH command from the
    /// configured [`CommandRunner`].
    ///
    /// # Security
    ///
    /// `remote_command` is passed verbatim to the SSH client. Ensure any
    /// caller-provided arguments are validated or quoted upstream.
    ///
    /// # Environment
    ///
    /// A configured `~/` identity is expanded through `HOME` from the process
    /// environment. A caller with an injected environment, such as an
    /// orchestrator, uses [`Syncer::run_remote_raw_with_env`] instead.
    pub fn run_remote_raw(
        &self,
        networking: &InstanceNetworking,
        remote_command: &str,
    ) -> Result<RemoteCommandOutput, SyncError> {
        self.run_remote_raw_with_env(networking, remote_command, &DefaultEnv)
    }

    /// Executes `remote_command` over SSH, reading `HOME` from `env`.
    ///
    /// The orchestrators pass the environment they carry; the unbounded entry
    /// point above installs `DefaultEnv` for callers without one.
    ///
    /// # Errors
    ///
    /// Returns the same failures as [`Syncer::run_remote_raw`].
    pub fn run_remote_raw_with_env(
        &self,
        networking: &InstanceNetworking,
        remote_command: &str,
        env: &(impl Env + ?Sized),
    ) -> Result<RemoteCommandOutput, SyncError> {
        self.run_ssh(&SshCall::new(networking, remote_command, None), env)
    }

    /// Executes `remote_command` over SSH, stopping it at `deadline`.
    ///
    /// The deadline is absolute and bounds this call alone. A runner that does
    /// not override [`CommandRunner::run_until`] may ignore it, so the bound is
    /// only as strong as the runner in use; the process-backed runners honour
    /// it, and a benchmark's [`crate::sync::DeadlineCommandRunner`] uses the earlier of the
    /// two deadlines.
    ///
    /// # Errors
    ///
    /// Propagates any failure to spawn or execute the SSH command from the
    /// configured [`CommandRunner`], including
    /// [`SyncError::DeadlineExceeded`] when the child is stopped.
    ///
    /// # Security
    ///
    /// `remote_command` is passed verbatim to the SSH client. Ensure any
    /// caller-provided arguments are validated or quoted upstream.
    pub fn run_remote_raw_until(
        &self,
        networking: &InstanceNetworking,
        remote_command: &str,
        deadline: Instant,
    ) -> Result<RemoteCommandOutput, SyncError> {
        self.run_remote_raw_until_with_env(
            networking,
            &BoundedRemoteCommand {
                command: remote_command,
                deadline,
            },
            &DefaultEnv,
        )
    }

    /// Executes `remote_command` over SSH, bounded by `deadline`, reading
    /// `HOME` from `env`.
    ///
    /// The orchestrators pass the environment they carry; the unbounded entry
    /// point above installs `DefaultEnv` for callers without one.
    ///
    /// # Errors
    ///
    /// Returns the same failures as [`Syncer::run_remote_raw_until`].
    pub fn run_remote_raw_until_with_env(
        &self,
        networking: &InstanceNetworking,
        call: &BoundedRemoteCommand<'_>,
        env: &(impl Env + ?Sized),
    ) -> Result<RemoteCommandOutput, SyncError> {
        self.run_ssh(
            &SshCall::new(networking, call.command, Some(call.deadline)),
            env,
        )
    }

    /// Mounts the cache volume and classifies the completed call.
    ///
    /// The adapter owns both the shell payload and the SSH status contract, so
    /// callers receive a typed outcome rather than a raw exit status. A
    /// failure to start the call is not a completed mount and stays a
    /// [`SyncError`]. `env` supplies `HOME` for a `~/` identity; the
    /// orchestrator passes its environment, and the production constructor
    /// installs `DefaultEnv`, so no process-wide `HOME` is read implicitly.
    pub(crate) fn mount_cache(
        &self,
        networking: &InstanceNetworking,
        env: &(impl Env + ?Sized),
    ) -> Result<CacheMountOutcome, SyncError> {
        let command = mount_cache_command(&self.config);
        let output = self.run_ssh(&SshCall::new(networking, &command, None), env)?;
        let host = networking.public_ip.to_string();
        Ok(CacheMountOutcome::classify(
            &output,
            &self.config.ssh_user,
            &host,
            networking.ssh_port,
        ))
    }

    /// Releases the cache volume before cleanup so the guest stops writing.
    ///
    /// The adapter owns the shell payload and turns the raw status into a
    /// typed outcome: callers receive `Ok(())` only when the release command
    /// exited successfully. A non-zero status and a transport failure are
    /// distinguished, while the orchestrator decides how to present either as
    /// a warning. `env` supplies `HOME` for a `~/` identity, exactly as for
    /// the mount and workload calls.
    ///
    /// When `teardown_deadline` is earlier than the release timeout, the
    /// release is bounded by the teardown budget so the following cleanup
    /// still starts with time left.
    ///
    /// # Errors
    ///
    /// Returns [`CacheReleaseError::CommandFailed`] when the remote command
    /// ran but exited unsuccessfully, or [`CacheReleaseError::Transport`] when
    /// the SSH call could not run or was stopped at the release deadline.
    pub(crate) fn release_cache_until(
        &self,
        call: &CacheReleaseCall<'_>,
        env: &(impl Env + ?Sized),
    ) -> Result<(), CacheReleaseError> {
        let command = release_cache_command(&self.config.volume_mount_path);
        // A stalled unmount must not stop cleanup: the volume is detached
        // next, and the warning already explains the failure.
        let release_deadline = Instant::now() + CACHE_RELEASE_TIMEOUT;
        let deadline = call
            .teardown_deadline
            .map_or(release_deadline, |budget| budget.min(release_deadline));
        let ssh_call =
            SshCall::new(call.networking, &command, Some(deadline)).tracking(call.control);
        match self.run_ssh(&ssh_call, env) {
            Ok(output) if output.exit_code == Some(0) => Ok(()),
            Ok(output) => Err(CacheReleaseError::CommandFailed {
                detail: remote_status_detail(&output),
            }),
            Err(error) => Err(CacheReleaseError::Transport {
                message: error.to_string(),
            }),
        }
    }

    /// Runs one SSH call, bounded when the call carries a deadline.
    ///
    /// Every SSH invocation goes through this helper, so the argument form,
    /// identity expansion and deadline handling cannot drift between callers.
    /// `env` supplies `HOME` for a `~/` identity; the public entry points pass
    /// `DefaultEnv` and the readiness probe injects its own.
    pub(super) fn run_ssh(
        &self,
        call: &SshCall<'_>,
        env: &(impl Env + ?Sized),
    ) -> Result<RemoteCommandOutput, SyncError> {
        let args = self.build_ssh_args(call.networking, call.command, env)?;
        let output = self.runner_for_call(call, &args)?;
        Ok(RemoteCommandOutput::from(output))
    }

    /// Dispatches one SSH call to the runner with its deadline and tracking.
    fn runner_for_call(
        &self,
        call: &SshCall<'_>,
        args: &[std::ffi::OsString],
    ) -> Result<crate::sync::CommandOutput, SyncError> {
        match (call.deadline, call.track) {
            (Some(deadline), Some(control)) => self.runner.run_until_tracked(
                &crate::sync::TrackedCommand {
                    program: &self.config.ssh_bin,
                    args,
                    deadline,
                },
                control,
            ),
            (Some(deadline), None) => self.runner.run_until(&self.config.ssh_bin, args, deadline),
            (None, _) => self.runner.run(&self.config.ssh_bin, args),
        }
    }

    /// Executes `remote_command` over SSH, reading `HOME` from `env`.
    ///
    /// # Parameters
    ///
    /// - `networking`: public address and SSH port of the target.
    /// - `remote_command`: workload command run in the remote workspace.
    /// - `env`: environment supplying `HOME` for a `~/` identity.
    ///
    /// # Returns
    ///
    /// The verified workload output carrying the command's exit status and
    /// captured streams.
    ///
    /// # Errors
    ///
    /// Returns the same failures as [`Syncer::run_remote`].
    pub fn run_remote_with_env(
        &self,
        networking: &InstanceNetworking,
        remote_command: &str,
        env: &(impl Env + ?Sized),
    ) -> Result<RemoteCommandOutput, SyncError> {
        self.run_remote_verified_with_env(
            networking,
            remote_command,
            &super::controlled::VerifiedCall { env, control: None },
        )
    }
}

/// Returns an error when `control` has already recorded a stop.
pub(super) fn stop_error_if_stopped(control: &RunControl, program: &str) -> Result<(), SyncError> {
    control
        .poll_stop()
        .map_or(Ok(()), |reason| Err(local_stop_error(program, reason)))
}

/// Classifies a runner error under a control that recorded a stop.
pub(super) fn classify_runner_error(
    control: &RunControl,
    program: &str,
    error: SyncError,
) -> SyncError {
    if let Some(reason) = control.poll_stop() {
        return local_stop_error_with_note(program, reason, &error);
    }
    error
}

/// Builds a cancellation error preserving any process-group cleanup note.
fn local_stop_error_with_note(program: &str, reason: StopReason, error: &SyncError) -> SyncError {
    match error {
        SyncError::Cancelled { stop_note, .. }
        | SyncError::DeadlineExceeded { stop_note, .. }
        | SyncError::Wait { stop_note, .. } => SyncError::Cancelled {
            program: program.to_owned(),
            reason,
            stop_note: stop_note.clone(),
        },
        _ => local_stop_error(program, reason),
    }
}

/// Returns the earlier of a per-call deadline and the control's deadline.
pub(super) fn effective_deadline(call: Option<Instant>, control: &RunControl) -> Option<Instant> {
    match (call, control.deadline()) {
        (Some(call_deadline), Some(control_deadline)) => Some(call_deadline.min(control_deadline)),
        (Some(call_deadline), None) => Some(call_deadline),
        (None, Some(control_deadline)) => Some(control_deadline),
        (None, None) => None,
    }
}

#[cfg(test)]
#[path = "ssh_tests.rs"]
mod tests;
