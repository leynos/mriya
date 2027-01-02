//! Git-aware rsync synchronization and remote command execution. The syncer
//! owns the transfer policy, the SSH option set and the optional lifetime
//! bound. Configuration, destination and runner types live in their own
//! modules so this file reads as one adapter.
//!
//! # Why one type owns transfers and remote commands
//!
//! rsync reaches the guest through the same SSH client, identity, host-key
//! options, runner and lifetime bound as remote commands. Splitting them would
//! duplicate those settings and let one half outlive a deadline; concerns stay
//! separate in `transfer.rs`, `ssh/args.rs`, `remote_command/` and
//! `host_probe.rs`.

use std::time::Instant;

use camino::Utf8Path;
use mockable::{DefaultEnv, Env};

use super::{
    WrapperOutcome,
    config::SyncConfig,
    transfer::{RsyncTree, classify_transfer},
    types::{CommandRunner, ProcessCommandRunner, RemoteCommandOutput, SyncDestination},
};
use crate::{backend::InstanceNetworking, provenance::SourceEnvironment, sync::SyncError};

/// A staged transfer and the absolute deadline that bounds it: the tree to
/// send, where it lands and the one bound, grouped for
/// [`Syncer::sync_staged_until`].
#[derive(Clone, Copy, Debug)]
pub struct StagedTransfer<'a> {
    /// Staged tree to send.
    pub source: &'a Utf8Path,
    /// Where the transfer lands.
    pub destination: &'a SyncDestination,
    /// Absolute time by which rsync must finish.
    pub deadline: Instant,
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
    /// workload command export that commit, its dirty state and tree digest.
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

    /// Reports whether this syncer's runner honours bounded calls.
    ///
    /// A bounded transfer or SSH call refuses a runner whose bounded methods
    /// ignore the deadline, so callers can reject such a configuration before
    /// starting work. The process-backed runners report `true`.
    #[must_use]
    pub fn supports_deadlines(&self) -> bool { self.runner.supports_deadlines() }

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

    /// Copies a workspace reference, reading `HOME` from `env` for the `--rsh`
    /// identity.
    ///
    /// The run domain carries only the domain-neutral
    /// [`crate::sync::WorkspaceSource`]; this
    /// adapter edge resolves it to the path rsync receives.
    ///
    /// # Errors
    ///
    /// Returns the same failures as [`Syncer::sync`].
    pub fn sync_workspace_with_env(
        &self,
        source: crate::sync::WorkspaceSource<'_>,
        destination: &SyncDestination,
        env: &(impl Env + ?Sized),
    ) -> Result<(), SyncError> {
        self.sync_with_env(source.as_path(), destination, env)
    }

    /// Runs git-aware rsync, reading `HOME` from `env` for the `--rsh` identity.
    ///
    /// The branch stages a working tree and asks for `.gitignore` filtering; a
    /// caller that has already staged sends the tree through
    /// [`Syncer::sync_exact_with_env`].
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
        self.sync_tree(RsyncTree::working(source, destination), env)
    }

    /// Transfers a staged tree exactly, reading `HOME` from `env`.
    ///
    /// The transfer keeps archive semantics, `--delete` and
    /// `--delete-excluded`, excludes `.git` (matching both a directory and a
    /// linked worktree's `.git` file), and deliberately omits the `.gitignore`
    /// filter: the staged tree is already the filtered result, so applying the
    /// filter again could drop a file that a `git archive` arm legitimately
    /// contains. `--delete-excluded` also removes `.git` metadata already at
    /// the destination, so the guest sees only the staged tree.
    ///
    /// # Errors
    ///
    /// Returns the same failures as [`Syncer::sync`].
    pub fn sync_exact_with_env(
        &self,
        source: &Utf8Path,
        destination: &SyncDestination,
        env: &(impl Env + ?Sized),
    ) -> Result<(), SyncError> {
        self.sync_tree(RsyncTree::staged(source, destination), env)
    }

    /// Transfers a staged tree exactly, bounded by the deadline it carries.
    ///
    /// A caller that has two transfers to make before one absolute bound, such
    /// as a paired comparison between arms, supplies the bound here so the
    /// transfer itself cannot outlive it. The runner's `run_captured_until`
    /// applies the deadline; a runner that reports no deadline support is
    /// refused before rsync starts, so the bound cannot be silently dropped.
    ///
    /// # Errors
    ///
    /// Returns [`SyncError::DeadlineUnsupported`] when the runner ignores
    /// deadlines, [`SyncError::DeadlineExceeded`] when the deadline stops
    /// rsync, or [`SyncError::CommandFailure`] when rsync fails on its own.
    pub fn sync_staged_until(
        &self,
        transfer: StagedTransfer<'_>,
        env: &(impl Env + ?Sized),
    ) -> Result<(), SyncError> {
        if !self.runner.supports_deadlines() {
            return Err(SyncError::DeadlineUnsupported {
                program: self.config.rsync_bin.clone(),
            });
        }
        self.sync_tree_until(
            RsyncTree::staged(transfer.source, transfer.destination),
            env,
            transfer.deadline,
        )
    }

    /// Runs one rsync transfer for the chosen tree policy, bounded.
    fn sync_tree_until(
        &self,
        tree: RsyncTree<'_>,
        env: &(impl Env + ?Sized),
        deadline: Instant,
    ) -> Result<(), SyncError> {
        let args = self.build_rsync_args_with_filter(&tree.transfer(), env)?;
        let output = self
            .runner
            .run_captured_until(&self.config.rsync_bin, &args, deadline)?;
        classify_transfer(&self.config.rsync_bin, &output)
    }

    /// Runs one rsync transfer for the chosen tree policy.
    fn sync_tree(&self, tree: RsyncTree<'_>, env: &(impl Env + ?Sized)) -> Result<(), SyncError> {
        let args = self.build_rsync_args_with_filter(&tree.transfer(), env)?;
        let output = self.runner.run(&self.config.rsync_bin, &args)?;
        classify_transfer(&self.config.rsync_bin, &output)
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
}

impl<R: CommandRunner> crate::provenance::SourceSyncer for Syncer<R> {
    fn probe_git(&self, source: &Utf8Path) -> crate::provenance::GitProbe {
        crate::provenance::probe_git_identity(self.runner(), source)
    }

    fn copy_tree(
        &self,
        source: &Utf8Path,
        destination: &Utf8Path,
    ) -> Result<(), crate::provenance::ProvenanceError> {
        self.sync(
            source,
            &SyncDestination::Local {
                path: destination.to_path_buf(),
            },
        )
        .map_err(|err| match err {
            SyncError::DeadlineExceeded {
                program, stop_note, ..
            } => crate::provenance::ProvenanceError::StagingExpired { program, stop_note },
            other => crate::provenance::ProvenanceError::StagingFailed {
                message: other.to_string(),
            },
        })
    }
}
