//! Cache-aware rsync transfers.
//!
//! A run with an attached cache volume must not descend into the mount inside
//! the destination or delete its entries, while a run without one must still
//! transfer a project directory below the configured mount path. These helpers
//! keep that policy with the transfer it governs, separate from the general
//! orchestration in the parent module.

use std::ffi::OsString;

use camino::Utf8Path;
use mockable::Env;

use super::{
    CommandRunner,
    SyncDestination,
    SyncError,
    Syncer,
    alias_guard,
    guest,
    remote_command,
    ssh::SshTarget,
    util,
};

/// Environment and cache state for one rsync transfer.
pub(super) struct SyncState<'a, E: Env + ?Sized> {
    /// Environment used to expand a `~/` SSH identity.
    pub(super) env: &'a E,
    /// Whether a mounted cache must be protected from the transfer.
    pub(super) has_attached_cache: bool,
}

impl<'a, E: Env + ?Sized> SyncState<'a, E> {
    /// Builds the state for a run whose cache is attached.
    pub(super) const fn with_cache(env: &'a E) -> Self {
        Self {
            env,
            has_attached_cache: true,
        }
    }

    /// Builds the state for a run with no attached cache.
    pub(super) const fn without_cache(env: &'a E) -> Self {
        Self {
            env,
            has_attached_cache: false,
        }
    }
}

impl<R: CommandRunner> Syncer<R> {
    /// Copies the workspace with an explicit environment and cache state.
    ///
    /// # Errors
    ///
    /// Returns the same failures as [`Syncer::sync_with_env`].
    pub(super) fn sync_with_state<E: Env + ?Sized>(
        &self,
        source: &Utf8Path,
        destination: &SyncDestination,
        state: &SyncState<'_, E>,
    ) -> Result<(), SyncError> {
        let args = self.build_rsync_args_with_state(source, destination, state)?;
        if state.has_attached_cache {
            self.verify_attached_cache_aliases(destination, state.env)?;
        }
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

    /// Builds the rsync argument list, excluding a cache only while one is
    /// attached.
    pub(super) fn build_rsync_args_with_state<E: Env + ?Sized>(
        &self,
        source: &Utf8Path,
        destination: &SyncDestination,
        state: &SyncState<'_, E>,
    ) -> Result<Vec<OsString>, SyncError> {
        if !source.is_dir() {
            return Err(SyncError::MissingSource {
                path: source.to_path_buf(),
            });
        }

        let mut args = vec![
            OsString::from("-az"),
            OsString::from("--delete"),
            OsString::from("--filter=:- .gitignore"),
            OsString::from("--exclude"),
            OsString::from(".git/"),
        ];
        // A cache mounted inside the destination must not be descended into
        // or have its entries deleted, but the exclusion applies only while a
        // volume is attached: without one there is no mounted cache to
        // protect, and a real project directory below the mount path must
        // transfer. The exclusion is scoped to the destination being written,
        // not to the configured workspace.
        if let Some(exclusion) = self.attached_cache_exclusion(destination, state)? {
            args.push(OsString::from("--exclude"));
            args.push(OsString::from(exclusion));
        }

        // `--` must follow every option and option value: an earlier
        // terminator would make rsync read the remaining flags as operands.
        // It must also immediately precede the paths, because a source or
        // destination that begins with `-` would otherwise be parsed as an
        // option.
        match destination {
            SyncDestination::Remote {
                user,
                host,
                port,
                path,
            } => {
                let remote_shell = self.build_remote_shell(*port, state.env)?;
                args.push(OsString::from("--rsh"));
                args.push(OsString::from(remote_shell));
                args.push(OsString::from("--"));
                args.push(OsString::from(format!("{source}/")));
                args.push(OsString::from(format!("{user}@{host}:{path}")));
            }
            SyncDestination::Local { path } => {
                args.push(OsString::from("--"));
                args.push(OsString::from(format!("{source}/")));
                args.push(OsString::from(path));
            }
        }

        Ok(args)
    }

    /// Returns the cache exclusion for `destination` when a cache is attached.
    ///
    /// An attached cache that is the destination or contains it is refused:
    /// the transfer runs with `--delete` and would remove cache entries that
    /// are absent from the local source, which no exclusion can protect
    /// because the mount itself is the write target.
    ///
    /// # Errors
    ///
    /// Returns [`SyncError::WorkspaceInsideCache`] when a remote destination is
    /// at or below the cache mount.
    fn attached_cache_exclusion(
        &self,
        destination: &SyncDestination,
        state: &SyncState<'_, impl Env + ?Sized>,
    ) -> Result<Option<String>, SyncError> {
        if !state.has_attached_cache {
            return Ok(None);
        }
        let SyncDestination::Remote { path, .. } = destination else {
            return Ok(None);
        };
        let mount_path = guest::MountPath::from(self.config.volume_mount_path.as_str());
        // Reject a relative destination before the lexical comparisons: rsync
        // resolves it against the guest login directory, so `work` would be
        // compared with an absolute mount and the guard would miss an overlap.
        if !path.as_str().starts_with('/') {
            return Err(SyncError::RemotePathNotAbsolute {
                remote_path: path.to_string(),
            });
        }
        // Rsync leaves wildcard characters active in a remote operand, so the
        // remote shell could expand the destination to a directory the guard
        // did not check. Refuse such spellings before rsync starts instead of
        // risking `--delete` in an unintended directory.
        if path.as_str().contains(['*', '?', '[', ']']) {
            return Err(SyncError::RemotePathWildcard {
                remote_path: path.to_string(),
            });
        }
        if remote_command::destination_within_cache(&mount_path, path) {
            return Err(SyncError::WorkspaceInsideCache {
                remote_path: path.to_string(),
                mount_path: self.config.volume_mount_path.clone(),
            });
        }
        Ok(remote_command::cache_exclusion(&mount_path, path))
    }

    /// Verifies on the guest that neither the actual destination supplied to
    /// this transfer nor the configured cache mount resolves through an alias.
    ///
    /// The lexical cache exclusion in [`Self::attached_cache_exclusion`] cannot
    /// see symbolic links on the guest. Running this check in the transfer
    /// itself protects direct [`Syncer::sync_with_env`] callers as well as the
    /// run workflow, and checks the destination argument rather than only the
    /// configured workspace path.
    ///
    /// # Errors
    ///
    /// Returns [`SyncError::WorkspaceAliased`] or [`SyncError::MountAliased`]
    /// when the guard reports an alias, and [`SyncError::CommandFailure`] when
    /// the check cannot complete. A local destination needs no guest check.
    fn verify_attached_cache_aliases(
        &self,
        destination: &SyncDestination,
        env: &(impl Env + ?Sized),
    ) -> Result<(), SyncError> {
        let SyncDestination::Remote {
            user,
            host,
            port,
            path,
        } = destination
        else {
            return Ok(());
        };
        let mount_path = self.config.volume_mount_path.as_str();
        let command = alias_guard::guest_alias_guard_script(
            path.as_str(),
            mount_path,
            remote_command::CACHE_GUARD_REFUSAL_STATUS,
        );
        let target = SshTarget {
            user,
            host,
            port: *port,
        };
        let args = self.build_ssh_args_for_target(target, &command, env)?;
        let output = self.runner.run(&self.config.ssh_bin, &args)?;
        if alias_guard::stdout_reports_status(&output.stdout, "workspace-aliased") {
            return Err(SyncError::WorkspaceAliased {
                remote_path: path.to_string(),
            });
        }
        if alias_guard::stdout_reports_status(&output.stdout, "mount-aliased") {
            return Err(SyncError::MountAliased {
                mount_path: self.config.volume_mount_path.clone(),
            });
        }
        if output.is_success() {
            return Ok(());
        }
        let status_text = output
            .code
            .map_or_else(|| String::from("unknown"), |code| code.to_string());
        let stderr = if output.stderr.is_empty() {
            output.stdout
        } else {
            output.stderr
        };
        Err(SyncError::CommandFailure {
            program: self.config.ssh_bin.clone(),
            status: output.code,
            status_text,
            stderr,
        })
    }

    /// Builds the `--rsh` value rsync uses to reach the instance.
    ///
    /// The remote shell is one command string, so it shares the option set
    /// `ssh` itself receives rather than growing a second copy of it; the
    /// identity flag is therefore expanded here exactly as it is for `ssh`.
    ///
    /// Every token is encoded with rsync's own remote-shell quoting rather
    /// than joined with bare spaces. Joining raw tokens let a configured path
    /// containing a space, or option syntax such as `-o ProxyCommand=...`,
    /// split into extra arguments to the transport. That is CWE-88 argument
    /// injection, reported as finding `3d77f6d0-63ec-4c78-a288-f4a0e6ecdd01`
    /// in issue #189. The direct SSH path already passes each option as its
    /// own argument, so both paths deliver the same argv after decoding.
    ///
    /// # Errors
    ///
    /// Returns [`SyncError::HomeUnavailable`] for the same reason as
    /// [`Syncer::common_ssh_options`], because this delegates to it.
    pub(super) fn build_remote_shell(
        &self,
        port: u16,
        env: &(impl Env + ?Sized),
    ) -> Result<String, SyncError> {
        let mut tokens = vec![self.config.ssh_bin.clone()];
        tokens.extend(
            self.common_ssh_options(port, env)?
                .iter()
                .map(|arg| arg.to_string_lossy().into_owned()),
        );
        Ok(util::encode_remote_shell(&tokens))
    }
}
