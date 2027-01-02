//! Cancellation-aware sync, SSH, and workload execution entry points.
//!
//! The controlled entry points observe a shared [`RunControl`] before each
//! child starts and while it runs. The workload path wraps the remote command
//! in the completion protocol so a verified status is distinguished from an
//! SSH transport failure, and a local stop is classified before any remote
//! output is interpreted.

use camino::Utf8Path;
use mockable::Env;

use super::{
    CacheMountOutcome,
    CommandRunner,
    ControlledCommand,
    RemoteCommandOutput,
    SyncDestination,
    SyncError,
    Syncer,
    mount_cache_command,
    ssh::{SshCall, classify_runner_error, effective_deadline, stop_error_if_stopped},
    workload::{new_nonce, verify_completion, wrap_workload},
};
use crate::{backend::InstanceNetworking, run_control::RunControl};

/// The environment and optional run control for a verified workload call.
pub(super) struct VerifiedCall<'a, E: Env + ?Sized> {
    /// Environment supplying `HOME` for a `~/` identity.
    pub(super) env: &'a E,
    /// Shared run control when the call belongs to a controlled run.
    pub(super) control: Option<&'a RunControl>,
}

/// The run control and environment shared by one controlled sync-layer call.
pub struct ControlledCall<'a, E: Env + ?Sized> {
    /// Shared stop and deadline state for the run.
    control: &'a RunControl,
    /// Environment supplying `HOME` for a `~/` identity.
    env: &'a E,
}

impl<'a, E: Env + ?Sized> ControlledCall<'a, E> {
    /// Builds a call context from a run control and an injected environment.
    ///
    /// # Parameters
    ///
    /// - `control`: shared stop, deadline, and process-group state.
    /// - `env`: environment supplying `HOME` for a `~/` identity.
    ///
    /// # Returns
    ///
    /// A borrowed call context reused across one controlled run's sync calls.
    #[must_use]
    pub const fn new(control: &'a RunControl, env: &'a E) -> Self { Self { control, env } }
}

/// The run control, program name, and environment for one internal call.
struct ControlledInvocation<'a, E: Env + ?Sized> {
    /// Shared stop and deadline state for the run.
    control: &'a RunControl,
    /// Program name used in stop diagnostics.
    program: &'a str,
    /// Environment supplying `HOME` for a `~/` identity.
    env: &'a E,
}

impl<'a, E: Env + ?Sized> ControlledInvocation<'a, E> {
    /// Binds a call to a program name under the given run control.
    const fn new(control: &'a RunControl, program: &'a str, env: &'a E) -> Self {
        Self {
            control,
            program,
            env,
        }
    }
}

impl<R: CommandRunner> Syncer<R> {
    /// Builds a sync destination using the configured SSH settings.
    #[must_use]
    pub fn destination_for(&self, networking: &InstanceNetworking) -> SyncDestination {
        self.config.remote_destination(networking)
    }

    /// Copies the workspace under `call`, reading `HOME` from its environment.
    ///
    /// A stop recorded on the control prevents the transfer or terminates its
    /// process group and reports [`SyncError::Cancelled`].
    ///
    /// # Parameters
    ///
    /// - `source`: local workspace root to copy.
    /// - `destination`: remote destination built from the instance networking.
    /// - `call`: run control and environment for this sync.
    ///
    /// # Returns
    ///
    /// `Ok(())` after a successful transfer, or a sync failure.
    ///
    /// # Errors
    ///
    /// Returns the same failures as [`Syncer::sync_with_env`], plus
    /// [`SyncError::Cancelled`] when the run is stopped.
    pub fn sync_controlled<E: Env + ?Sized>(
        &self,
        source: &Utf8Path,
        destination: &SyncDestination,
        call: &ControlledCall<'_, E>,
    ) -> Result<(), SyncError> {
        self.sync_with_control(source, destination, call)
    }

    /// Copies the workspace under a borrowed controlled-call context.
    fn sync_with_control<E: Env + ?Sized>(
        &self,
        source: &Utf8Path,
        destination: &SyncDestination,
        call: &ControlledCall<'_, E>,
    ) -> Result<(), SyncError> {
        let invocation = ControlledInvocation::new(call.control, &self.config.rsync_bin, call.env);
        let active = &invocation;
        stop_error_if_stopped(active.control, active.program)?;
        let args = self.build_rsync_args(source, destination, active.env)?;
        let output = self
            .runner
            .run_controlled(
                &ControlledCommand {
                    program: &self.config.rsync_bin,
                    args: &args,
                    deadline: active.control.deadline(),
                },
                active.control,
            )
            .map_err(|error| classify_runner_error(active.control, active.program, error))?;
        stop_error_if_stopped(active.control, active.program)?;
        if output.is_success() {
            return Ok(());
        }
        let status_text = output
            .code
            .map_or_else(|| String::from("unknown"), |code| code.to_string());
        Err(SyncError::CommandFailure {
            program: self.config.rsync_bin.clone(),
            status: output.code,
            status_text,
            stderr: output.stderr,
        })
    }

    /// Executes a workload over SSH under `call`.
    ///
    /// The command is wrapped in the completion protocol. A local stop is
    /// classified before the remote output is interpreted, and a missing or
    /// malformed record is a [`SyncError::Transport`] rather than a workload
    /// status.
    ///
    /// # Parameters
    ///
    /// - `networking`: public address and SSH port of the target.
    /// - `remote_command`: workload command run in the remote workspace.
    /// - `call`: run control and environment for this call.
    ///
    /// # Returns
    ///
    /// The verified remote-command output, with its work
    /// [`exit_code`](RemoteCommandOutput::exit_code) and streams.
    ///
    /// # Errors
    ///
    /// Returns the same failures as [`Syncer::run_remote_with_env`], plus
    /// [`SyncError::Cancelled`] when the run is stopped.
    pub fn run_remote_controlled<E: Env + ?Sized>(
        &self,
        networking: &InstanceNetworking,
        remote_command: &str,
        call: &ControlledCall<'_, E>,
    ) -> Result<RemoteCommandOutput, SyncError> {
        self.run_remote_with_control(networking, remote_command, call)
    }

    /// Executes a raw remote command over SSH under `call`.
    ///
    /// This path deliberately omits the completion protocol, so readiness
    /// probes, cache mounts, hooks, and cloud-init checks are not reported as
    /// workload transport failures.
    ///
    /// # Parameters
    ///
    /// - `networking`: public address and SSH port of the target.
    /// - `remote_command`: raw shell command sent over SSH.
    /// - `call`: run control and environment for this call.
    ///
    /// # Returns
    ///
    /// The SSH command output with its raw exit status and streams.
    ///
    /// # Errors
    ///
    /// Returns the same failures as [`Syncer::run_remote_raw_with_env`], plus
    /// [`SyncError::Cancelled`] when the run is stopped.
    pub fn run_remote_raw_controlled<E: Env + ?Sized>(
        &self,
        networking: &InstanceNetworking,
        remote_command: &str,
        call: &ControlledCall<'_, E>,
    ) -> Result<RemoteCommandOutput, SyncError> {
        let ssh_call = SshCall::new(networking, remote_command, None);
        self.run_raw_controlled(&ssh_call, call)
    }

    /// Executes a raw remote command bounded by `bounded.deadline` under `call`.
    ///
    /// # Parameters
    ///
    /// - `networking`: public address and SSH port of the target.
    /// - `bounded`: raw command and its per-call absolute deadline.
    /// - `call`: run control and environment for this call.
    ///
    /// # Returns
    ///
    /// The SSH command output with its raw exit status and streams.
    ///
    /// # Errors
    ///
    /// Returns the same failures as [`Syncer::run_remote_raw_until_with_env`],
    /// plus [`SyncError::Cancelled`] when the run is stopped.
    pub fn run_remote_raw_until_controlled<E: Env + ?Sized>(
        &self,
        networking: &InstanceNetworking,
        bounded: &super::BoundedRemoteCommand<'_>,
        call: &ControlledCall<'_, E>,
    ) -> Result<RemoteCommandOutput, SyncError> {
        let ssh_call = SshCall::new(networking, bounded.command, Some(bounded.deadline));
        self.run_raw_controlled(&ssh_call, call)
    }

    /// Executes one raw SSH call under a controlled-call context.
    fn run_raw_controlled<E: Env + ?Sized>(
        &self,
        ssh_call: &SshCall<'_>,
        call: &ControlledCall<'_, E>,
    ) -> Result<RemoteCommandOutput, SyncError> {
        let invocation = ControlledInvocation::new(call.control, &self.config.ssh_bin, call.env);
        stop_error_if_stopped(invocation.control, invocation.program)?;
        let output = self.run_ssh_controlled(ssh_call, invocation.env, Some(invocation.control))?;
        stop_error_if_stopped(invocation.control, invocation.program)?;
        Ok(output)
    }

    /// Mounts the configured cache volume under `control`.
    ///
    /// # Errors
    ///
    /// Returns the same failures as `mount_cache`, plus
    /// [`SyncError::Cancelled`] when the run is stopped.
    pub(crate) fn mount_cache_controlled(
        &self,
        networking: &InstanceNetworking,
        env: &(impl Env + ?Sized),
        control: &RunControl,
    ) -> Result<CacheMountOutcome, SyncError> {
        stop_error_if_stopped(control, &self.config.ssh_bin)?;
        let command = mount_cache_command(&self.config);
        // A completed transport failure is classified rather than masked by a
        // stop recorded while the mount was in flight; the run layer then
        // reports the stop status with this diagnostic. A stop before the call
        // still returns early above.
        let output = self.run_ssh_controlled(
            &SshCall {
                networking,
                command: &command,
                deadline: None,
                track: None,
            },
            env,
            Some(control),
        )?;
        let host = networking.public_ip.to_string();
        Ok(CacheMountOutcome::classify(
            &output,
            &self.config.ssh_user,
            &host,
            networking.ssh_port,
        ))
    }

    /// Runs one SSH call, optionally under a shared run control.
    ///
    /// When `control` is present, its stop state and deadline bound the call
    /// through [`CommandRunner::run_controlled`], and a stop is classified
    /// before the output is returned. `env` supplies `HOME` for a `~/`
    /// identity.
    pub(super) fn run_ssh_controlled(
        &self,
        call: &SshCall<'_>,
        env: &(impl Env + ?Sized),
        control: Option<&RunControl>,
    ) -> Result<RemoteCommandOutput, SyncError> {
        if let Some(active) = control {
            stop_error_if_stopped(active, &self.config.ssh_bin)?;
        }
        let args = self.build_ssh_args(call.networking, call.command, env)?;
        let output = match control {
            Some(active) => self
                .runner
                .run_controlled(
                    &ControlledCommand {
                        program: &self.config.ssh_bin,
                        args: &args,
                        deadline: effective_deadline(call.deadline, active),
                    },
                    active,
                )
                .map_err(|error| classify_runner_error(active, &self.config.ssh_bin, error))?,
            None => call.deadline.map_or_else(
                || self.runner.run(&self.config.ssh_bin, &args),
                |deadline| self.runner.run_until(&self.config.ssh_bin, &args, deadline),
            )?,
        };
        Ok(RemoteCommandOutput::from(output))
    }

    /// Runs a workload with the completion protocol and optional control.
    pub(super) fn run_remote_verified_with_env<E: Env + ?Sized>(
        &self,
        networking: &InstanceNetworking,
        remote_command: &str,
        call: &VerifiedCall<'_, E>,
    ) -> Result<RemoteCommandOutput, SyncError> {
        if let Some(active) = call.control {
            stop_error_if_stopped(active, &self.config.ssh_bin)?;
        }
        let wrapped = self.build_remote_command(remote_command);
        let nonce = new_nonce();
        let with_record = wrap_workload(&wrapped, &nonce);
        let output = self.run_ssh_controlled(
            &SshCall {
                networking,
                command: &with_record,
                deadline: None,
                track: None,
            },
            call.env,
            call.control,
        )?;
        if let Some(active) = call.control {
            stop_error_if_stopped(active, &self.config.ssh_bin)?;
        }
        verify_completion(output, &nonce)
    }

    /// Runs a workload with the completion protocol under a controlled call.
    fn run_remote_with_control<E: Env + ?Sized>(
        &self,
        networking: &InstanceNetworking,
        remote_command: &str,
        call: &ControlledCall<'_, E>,
    ) -> Result<RemoteCommandOutput, SyncError> {
        let invocation = ControlledInvocation::new(call.control, &self.config.ssh_bin, call.env);
        stop_error_if_stopped(invocation.control, invocation.program)?;
        let output = self.run_remote_verified_with_env(
            networking,
            remote_command,
            &VerifiedCall {
                env: invocation.env,
                control: Some(invocation.control),
            },
        )?;
        stop_error_if_stopped(invocation.control, invocation.program)?;
        Ok(output)
    }
}
