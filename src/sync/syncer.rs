//! Git-aware rsync synchronization and remote command execution.
//!
//! The syncer owns the transfer policy, the SSH option set and the optional
//! lifetime bound. Configuration, destination and runner types live in their
//! own modules so this file reads as one adapter.

use std::ffi::OsString;

use camino::Utf8Path;
use mockable::{DefaultEnv, Env};

use super::{
    WrapperOutcome,
    config::SyncConfig,
    types::{CommandRunner, ProcessCommandRunner, RemoteCommandOutput, SyncDestination},
};
use crate::{backend::InstanceNetworking, provenance::SourceEnvironment, sync::SyncError};

/// Which filter policy an rsync transfer applies.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum RsyncFilter {
    /// Apply the source's `.gitignore` filter and exclude `.git/`.
    GitIgnore,
    /// Transfer the staged tree exactly, excluding only `.git/`.
    Exact,
}

impl RsyncFilter {
    /// Returns the rsync option that implements the policy, if any.
    const fn option(self) -> Option<&'static str> {
        match self {
            Self::GitIgnore => Some("--filter=:- .gitignore"),
            Self::Exact => None,
        }
    }
}

/// Orchestrates rsync plus remote execution.
#[derive(Clone, Debug)]
pub struct Syncer<R: CommandRunner> {
    /// Values controlling the binary paths and rsync options.
    pub(super) config: SyncConfig,
    /// Process runner used for every rsync and ssh invocation.
    pub(super) runner: R,
    /// Absolute time by which every remote invocation must finish.
    ///
    /// `None` on every ordinary construction path, which keeps the remote
    /// command text unchanged. A run that declares a lifetime sets it so a
    /// stalled `ssh` is stopped rather than allowed to outlive the instance.
    pub(super) command_deadline: Option<std::time::Instant>,
    /// Source facts exported into every remote command, when recording.
    ///
    /// `None` on every ordinary construction path, which keeps the command
    /// text unchanged.
    pub(super) source_environment: Option<SourceEnvironment>,
}

impl Syncer<ProcessCommandRunner> {
    /// Convenience constructor that wires the real process runner.
    ///
    /// # Errors
    ///
    /// Returns [`SyncError::InvalidConfig`] when validation fails.
    pub fn with_process_runner(config: SyncConfig) -> Result<Self, SyncError> {
        Self::new(config, ProcessCommandRunner)
    }
}

impl<R: CommandRunner> Syncer<R> {
    /// Creates a new syncer using the provided runner and configuration.
    ///
    /// # Errors
    ///
    /// Returns [`SyncError::InvalidConfig`] when configuration validation
    /// fails.
    pub fn new(config: SyncConfig, runner: R) -> Result<Self, SyncError> {
        config.validate()?;
        Ok(Self {
            config,
            runner,
            command_deadline: None,
            source_environment: None,
        })
    }

    /// Bounds every remote invocation by `deadline`.
    ///
    /// The bound is applied in the remote shell with `timeout`, so an `ssh`
    /// that never returns cannot outlive the instance's declared lifetime.
    /// That guest timer is secondary: pair this with a deadline-aware process
    /// runner, such as [`crate::sync::DeadlineCommandRunner`], so a stalled
    /// SSH transport is stopped locally as well. Local rsync and Git commands
    /// are not otherwise affected.
    ///
    /// For example, a deadline ten minutes away makes each remote command start
    /// with `timeout --signal=TERM <remaining>s sh -c ...`.
    #[must_use]
    pub const fn with_command_deadline(mut self, deadline: std::time::Instant) -> Self {
        self.command_deadline = Some(deadline);
        self
    }

    /// Returns whether a command deadline is configured.
    #[must_use]
    pub const fn has_command_deadline(&self) -> bool { self.command_deadline.is_some() }

    /// Returns the command deadline every remote command is wrapped with.
    #[must_use]
    pub const fn command_deadline(&self) -> Option<std::time::Instant> { self.command_deadline }

    /// Creates a remote directory before a transfer that needs it.
    ///
    /// This is used for comparison arms, whose parent path may not exist on
    /// the guest. It avoids depending on rsync's `--mkpath`, which older
    /// binaries reject.
    ///
    /// # Errors
    ///
    /// Propagates a failure to run the `mkdir -p` command.
    pub fn ensure_remote_directory(
        &self,
        networking: &InstanceNetworking,
        path: &Utf8Path,
    ) -> Result<(), SyncError> {
        self.ensure_remote_directory_with_env(networking, path, &DefaultEnv)
    }

    /// Creates a remote directory, reading `HOME` from `env`.
    ///
    /// # Errors
    ///
    /// Returns the same failures as [`Syncer::ensure_remote_directory`].
    pub fn ensure_remote_directory_with_env(
        &self,
        networking: &InstanceNetworking,
        path: &Utf8Path,
        env: &(impl Env + ?Sized),
    ) -> Result<(), SyncError> {
        let escaped = shell_escape::unix::escape(path.as_str().into());
        let output =
            self.run_remote_raw_with_env(networking, &format!("mkdir -p -- {escaped}"), env)?;
        match output.wrapper {
            WrapperOutcome::DeadlineExceeded => {
                return Err(SyncError::DeadlineExceeded {
                    program: String::from("mkdir"),
                    stop_note: String::new(),
                });
            }
            WrapperOutcome::WrapperFailed => {
                return Err(SyncError::CommandFailure {
                    program: String::from("mkdir"),
                    status: output.exit_code,
                    status_text: String::from("wrapper failed"),
                    stderr: String::from("the guest deadline wrapper could not run mkdir"),
                });
            }
            WrapperOutcome::WorkloadFinished => {}
        }
        if output.exit_code == Some(0) {
            return Ok(());
        }
        let status_text = output
            .exit_code
            .map_or_else(|| String::from("unknown"), |code| code.to_string());
        Err(SyncError::CommandFailure {
            program: String::from("mkdir"),
            status: output.exit_code,
            status_text,
            stderr: output.stderr,
        })
    }

    /// Exports a staged source's three `MRIYA_SOURCE_*` values remotely.
    ///
    /// For example, a recorder that staged commit `abc123` makes every
    /// workload command start by exporting that commit, its dirty state and
    /// the tree digest.
    #[must_use]
    pub fn with_source_environment(mut self, environment: SourceEnvironment) -> Self {
        self.source_environment = Some(environment);
        self
    }

    /// Returns a reference to the underlying configuration.
    #[must_use]
    pub const fn config(&self) -> &SyncConfig { &self.config }

    /// Returns a reference to the runner every command goes through.
    ///
    /// Callers that need to run a local probe with the same runner, such as the
    /// provenance Git probe, read it here rather than constructing a second
    /// runner that a test could not observe.
    #[must_use]
    pub const fn runner(&self) -> &R { &self.runner }

    /// Runs git-aware rsync from `source` to the chosen destination.
    ///
    /// # Errors
    ///
    /// Returns [`SyncError::MissingSource`] when the source directory is
    /// absent, or [`SyncError::CommandFailure`] if `rsync` returns a non-zero
    /// exit code.
    pub fn sync(&self, source: &Utf8Path, destination: &SyncDestination) -> Result<(), SyncError> {
        self.sync_with_env(source, destination, &DefaultEnv)
    }

    /// Runs git-aware rsync, reading `HOME` from `env` for the `--rsh` identity.
    ///
    /// # Errors
    ///
    /// Returns the same failures as [`Syncer::sync`].
    pub fn sync_with_env(
        &self,
        source: &Utf8Path,
        destination: &SyncDestination,
        env: &(impl Env + ?Sized),
    ) -> Result<(), SyncError> {
        self.sync_with(source, destination, RsyncFilter::GitIgnore, env)
    }

    /// Transfers `source` exactly as staged.
    ///
    /// The transfer keeps archive semantics and `--delete`, excludes `.git/`,
    /// and deliberately omits the `.gitignore` filter: the staged tree is
    /// already the filtered result, so applying the filter again could drop a
    /// file that a `git archive` arm legitimately contains.
    ///
    /// # Errors
    ///
    /// Returns [`SyncError::MissingSource`] when the source directory is
    /// absent, or [`SyncError::CommandFailure`] if `rsync` fails.
    pub fn sync_exact(
        &self,
        source: &Utf8Path,
        destination: &SyncDestination,
    ) -> Result<(), SyncError> {
        self.sync_exact_with_env(source, destination, &DefaultEnv)
    }

    /// Transfers a staged tree exactly, reading `HOME` from `env`.
    ///
    /// # Errors
    ///
    /// Returns the same failures as [`Syncer::sync_exact`].
    pub fn sync_exact_with_env(
        &self,
        source: &Utf8Path,
        destination: &SyncDestination,
        env: &(impl Env + ?Sized),
    ) -> Result<(), SyncError> {
        self.sync_with(source, destination, RsyncFilter::Exact, env)
    }

    /// Runs one rsync transfer with the chosen filter policy.
    fn sync_with(
        &self,
        source: &Utf8Path,
        destination: &SyncDestination,
        filter: RsyncFilter,
        env: &(impl Env + ?Sized),
    ) -> Result<(), SyncError> {
        let args = self.build_rsync_args_with_filter(source, destination, filter, env)?;
        let output = self.runner.run(&self.config.rsync_bin, &args)?;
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

    /// Performs a sync followed by execution of `remote_command` via SSH.
    ///
    /// # Errors
    ///
    /// Returns any error from [`Syncer::sync`] or [`Syncer::run_remote`].
    ///
    /// # Security
    ///
    /// `remote_command` is passed verbatim to the SSH client after the working
    /// directory prefix; callers must ensure any untrusted input is sanitized
    /// before invoking this method.
    pub fn sync_and_run(
        &self,
        source: &Utf8Path,
        networking: &InstanceNetworking,
        remote_command: &str,
    ) -> Result<RemoteCommandOutput, SyncError> {
        let destination = self.config.remote_destination(networking);
        self.sync(source, &destination)?;
        self.run_remote(networking, remote_command)
    }

    /// Builds a sync destination using the configured SSH settings.
    #[must_use]
    pub fn destination_for(&self, networking: &InstanceNetworking) -> SyncDestination {
        self.config.remote_destination(networking)
    }

    /// Builds a destination for one named comparison arm.
    ///
    /// The arm directory is `<remote_path>/<arm>`, so two arms never overwrite
    /// each other's transferred tree. The caller validates the arm name before
    /// calling this.
    #[must_use]
    pub fn arm_destination_for(
        &self,
        networking: &InstanceNetworking,
        arm: &str,
    ) -> SyncDestination {
        let path = camino::Utf8PathBuf::from(&self.config.remote_path).join(arm);
        SyncDestination::Remote {
            user: self.config.ssh_user.clone(),
            host: networking.public_ip.to_string(),
            port: networking.ssh_port,
            path,
        }
    }

    /// Builds the rsync argument list for a git-aware transfer.
    #[cfg(test)]
    pub(super) fn build_rsync_args(
        &self,
        source: &Utf8Path,
        destination: &SyncDestination,
        env: &(impl Env + ?Sized),
    ) -> Result<Vec<OsString>, SyncError> {
        self.build_rsync_args_with_filter(source, destination, RsyncFilter::GitIgnore, env)
    }

    /// Builds the rsync argument list for one transfer with `filter`.
    fn build_rsync_args_with_filter(
        &self,
        source: &Utf8Path,
        destination: &SyncDestination,
        filter: RsyncFilter,
        env: &(impl Env + ?Sized),
    ) -> Result<Vec<OsString>, SyncError> {
        if !source.is_dir() {
            return Err(SyncError::MissingSource {
                path: source.to_path_buf(),
            });
        }

        let mut args = vec![OsString::from("-az"), OsString::from("--delete")];
        if let Some(option) = filter.option() {
            args.push(OsString::from(option));
        }
        if filter == RsyncFilter::Exact {
            // Same-size, same-mtime files can differ; an exact transfer must
            // compare contents rather than trust the quick check.
            args.push(OsString::from("--checksum"));
        }
        args.push(OsString::from("--exclude"));
        args.push(OsString::from(".git/"));

        // `--` must follow every option and option value: an earlier
        // terminator would make rsync read the remaining flags as operands.
        // It must also immediately precede the paths, because a source or
        // destination that begins with `-` would otherwise be parsed as an
        // option and could silently transfer nothing.
        match destination {
            SyncDestination::Remote {
                user,
                host,
                port,
                path,
            } => {
                let remote_shell = self.build_remote_shell(*port, env)?;
                let rsync_host = if host.contains(':') {
                    format!("[{host}]")
                } else {
                    host.clone()
                };
                args.push(OsString::from("--rsh"));
                args.push(OsString::from(remote_shell));
                args.push(OsString::from("--"));
                args.push(OsString::from(format!("{source}/")));
                args.push(OsString::from(format!("{user}@{rsync_host}:{path}")));
            }
            SyncDestination::Local { path } => {
                args.push(OsString::from("--"));
                args.push(OsString::from(format!("{source}/")));
                args.push(OsString::from(path));
            }
        }

        Ok(args)
    }
}
