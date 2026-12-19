//! SSH invocation helpers and the bounded raw-command entry points.
//!
//! Every SSH call funnels through [`Syncer::run_ssh`], which owns argument
//! construction, identity expansion and the optional deadline. The readiness
//! probe injects its environment; the public entry points use `DefaultEnv`.

use std::time::Instant;

use mockable::{DefaultEnv, Env};

use super::{
    CacheRouting,
    CommandRunner,
    RemoteCommandOutput,
    SyncError,
    Syncer,
    guest::GuardToken,
};
use crate::backend::InstanceNetworking;

/// Explicit SSH user, host and port for one invocation.
#[derive(Clone, Copy, Debug)]
pub(super) struct SshTarget<'a> {
    /// Login account on the guest.
    pub(super) user: &'a str,
    /// Guest address or hostname.
    pub(super) host: &'a str,
    /// SSH port number.
    pub(super) port: u16,
}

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

/// A remote command together with the cache routing it must apply.
///
/// Grouped so the cache env-accepting entry point stays within the argument
/// budget, mirroring [`BoundedRemoteCommand`] for the deadline case.
pub struct CachedRemoteCommand<'a> {
    /// Command passed verbatim to the remote shell.
    pub command: &'a str,
    /// Cache routing preamble the command requires.
    pub routing: &'a CacheRouting,
}

/// One SSH invocation: where it goes, what it runs, and how it is bounded.
pub(super) struct SshCall<'a> {
    /// Destination the call targets.
    pub(super) networking: &'a InstanceNetworking,
    /// Command passed verbatim to the remote shell.
    pub(super) command: &'a str,
    /// Absolute deadline for the child; `None` lets it finish on its own.
    pub(super) deadline: Option<Instant>,
}

impl<'a> SshCall<'a> {
    /// Builds an unbounded call to `networking` running `command`.
    const fn new(networking: &'a InstanceNetworking, command: &'a str) -> Self {
        Self {
            networking,
            command,
            deadline: None,
        }
    }

    /// Adds the absolute deadline that bounds this call.
    const fn bounded(self, deadline: Instant) -> Self {
        Self {
            networking: self.networking,
            command: self.command,
            deadline: Some(deadline),
        }
    }
}

/// Reports whether `text` contains `marker` as a complete protocol line.
///
/// The guard writes its markers with `printf '\n%s\n'`, starting each marker
/// on a fresh line even after unterminated SSH startup stderr, so the line
/// consists of the marker alone. OpenSSH diagnostics can include the sent
/// command (and therefore the marker literals) inside a prefixed log line;
/// matching only a complete line keeps those diagnostics from proving that the
/// workload ran or that the guard refused.
fn has_protocol_line(text: &str, marker: &str) -> bool { text.lines().any(|line| line == marker) }

/// Returns the guard's diagnostic when `output` is a refused cache setup.
///
/// Only a required routing can produce the per-invocation markers, and an
/// ordinary run's output is never inspected. A refusal must carry the guard's
/// reserved exit status and a complete refusal-marker line, and must not carry
/// a complete started-marker line. The guard prints the started marker after
/// verification and before the workload runs, so a workload that echoes the
/// token from its own command line and exits with status 125 is still a
/// workload, while SSH diagnostics that quote the command do not look like
/// protocol lines.
fn guard_refusal(
    routing: &CacheRouting,
    output: &RemoteCommandOutput,
    guard_token: &GuardToken,
) -> Option<String> {
    if !matches!(routing, CacheRouting::Required { .. })
        || output.exit_code != Some(super::remote_command::CACHE_GUARD_REFUSAL_STATUS)
    {
        return None;
    }
    let started = guard_token.started_marker();
    if has_protocol_line(&output.stderr, &started) || has_protocol_line(&output.stdout, &started) {
        return None;
    }
    let refusal = guard_token.refusal_marker();
    let stderr = output.stderr.trim();
    if has_protocol_line(stderr, &refusal) {
        return Some(stderr.to_owned());
    }
    let stdout = output.stdout.trim();
    if has_protocol_line(stdout, &refusal) {
        return Some(stdout.to_owned());
    }
    None
}

/// Removes the guard's first started marker from captured standard error.
///
/// The guard prints the marker on standard error as its proof that a workload
/// was allowed to run, before the workload output begins. The guard frames the
/// marker with a leading newline so it stays a complete line after unterminated
/// SSH startup stderr; stripping the marker also removes that framing newline
/// without disturbing any startup or workload newline. Only the first
/// occurrence is protocol output; a workload that prints the same marker itself
/// keeps its line. Standard output never carries the protocol marker.
fn strip_guard_started_marker(
    mut output: RemoteCommandOutput,
    guard_token: &GuardToken,
) -> RemoteCommandOutput {
    let marker = guard_token.started_marker();
    output.stderr = strip_first_marker_line(&output.stderr, &marker);
    output
}

/// Removes the first complete line equal to `marker` and its framing newline.
fn strip_first_marker_line(text: &str, marker: &str) -> String {
    let mut kept = String::with_capacity(text.len());
    let mut removed = false;
    for line in text.split_inclusive('\n') {
        let bare = line.strip_suffix('\n').unwrap_or(line);
        if !removed && bare == marker {
            removed = true;
            if kept.ends_with('\n') {
                kept.pop();
            }
            continue;
        }
        kept.push_str(line);
    }
    kept
}

impl<R: CommandRunner> Syncer<R> {
    /// Builds the `ssh` argument list for one remote command.
    ///
    /// # Errors
    ///
    /// Returns [`SyncError::HomeUnavailable`] when the configured identity
    /// file starts with `~/` and `HOME` cannot be decoded, because
    /// `ssh` would otherwise be handed the literal path `~/…` and fail for a
    /// reason the user cannot act on.
    pub(super) fn build_ssh_args(
        &self,
        networking: &InstanceNetworking,
        remote_command: &str,
        env: &(impl Env + ?Sized),
    ) -> Result<Vec<std::ffi::OsString>, SyncError> {
        self.build_ssh_args_for_target(
            SshTarget {
                user: &self.config.ssh_user,
                host: &networking.public_ip.to_string(),
                port: networking.ssh_port,
            },
            remote_command,
            env,
        )
    }

    /// Builds the `ssh` argument list for an explicit target.
    ///
    /// Shared by the instance-networking helpers and direct cache transfers so
    /// both paths deliver the same SSH options and identity expansion.
    pub(super) fn build_ssh_args_for_target(
        &self,
        target: SshTarget<'_>,
        remote_command: &str,
        env: &(impl Env + ?Sized),
    ) -> Result<Vec<std::ffi::OsString>, SyncError> {
        let mut args = self.common_ssh_options(target.port, env)?;
        args.push(std::ffi::OsString::from(format!(
            "{}@{}",
            target.user, target.host
        )));
        args.push(std::ffi::OsString::from(remote_command));
        Ok(args)
    }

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
        self.run_ssh(&SshCall::new(networking, remote_command), env)
    }

    /// Executes `remote_command` with cache routing, reading `HOME` from `env`.
    ///
    /// # Parameters
    ///
    /// - `networking`: public address and SSH port of the instance.
    /// - `call`: command to run and the cache routing preamble it requires.
    /// - `env`: environment used to expand a `~/` SSH identity.
    ///
    /// # Returns
    ///
    /// The captured [`RemoteCommandOutput`]. A non-zero remote exit status is
    /// returned as part of that output rather than reported as a
    /// [`SyncError`], so the caller can preserve the remote status.
    ///
    /// # Errors
    ///
    /// Propagates any failure to spawn or execute the SSH command. Returns
    /// [`SyncError::CacheSetup`] when the cache guard refused to start the
    /// workload: that refusal is a setup failure, and reporting it as a
    /// workload status would hide that the command never ran.
    pub fn run_remote_with_cache_env(
        &self,
        networking: &InstanceNetworking,
        call: &CachedRemoteCommand<'_>,
        env: &(impl Env + ?Sized),
    ) -> Result<RemoteCommandOutput, SyncError> {
        // One token must serve both the command and the classifier: generating
        // it twice would make every genuine refusal impossible to recognize.
        let guard_token = super::remote_command::generate_guard_token();
        let command =
            self.build_remote_command_with_token(call.command, call.routing, &guard_token);
        let output = if matches!(call.routing, CacheRouting::Required { .. }) {
            let args = self.build_ssh_args(networking, &command, env)?;
            let marker = guard_token.started_marker();
            let output = self.runner.run_with_hidden_forwarded_stderr_line(
                &self.config.ssh_bin,
                &args,
                &marker,
            )?;
            RemoteCommandOutput::from(output)
        } else {
            self.run_remote_raw_with_env(networking, &command, env)?
        };
        if let Some(message) = guard_refusal(call.routing, &output, &guard_token) {
            return Err(SyncError::CacheSetup { message });
        }
        Ok(strip_guard_started_marker(output, &guard_token))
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
            &SshCall::new(networking, call.command).bounded(call.deadline),
            env,
        )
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
        let output = call.deadline.map_or_else(
            || self.runner.run(&self.config.ssh_bin, &args),
            |deadline| self.runner.run_until(&self.config.ssh_bin, &args, deadline),
        )?;

        Ok(RemoteCommandOutput::from(output))
    }
}
