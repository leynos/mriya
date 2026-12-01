//! Git-aware rsync synchronization and remote command execution applying
//! `.gitignore` filters and wrapping SSH commands while preserving remote
//! exit codes.

use std::ffi::OsString;

use camino::Utf8Path;
use mockable::{DefaultEnv, Env};

use crate::backend::InstanceNetworking;

mod config;
mod remote_command;
mod ssh;
mod types;
mod util;

pub use camino::Utf8PathBuf;
pub use config::{
    DEFAULT_REMOTE_PATH,
    DEFAULT_VOLUME_MOUNT_PATH,
    SyncConfig,
    SyncConfigLoadError,
    SyncError,
};
pub use remote_command::{CACHE_SUBDIRECTORIES, CacheRouting, create_cache_directories_command};
pub use types::{
    CommandOutput,
    CommandRunner,
    DeadlineCommandRunner,
    ProcessCommandRunner,
    RemoteCommandOutput,
    StreamingCommandRunner,
    SyncDestination,
};
pub use util::{
    HomeUnavailable,
    expand_tilde,
    expand_tilde_with_env,
    expand_tilde_with_home,
    home_from_env,
};

/// Orchestrates rsync plus remote execution.
#[derive(Clone, Debug)]
pub struct Syncer<R: CommandRunner> {
    /// Values controlling the binary paths and rsync options.
    config: SyncConfig,
    /// Process runner used for every rsync and ssh invocation.
    runner: R,
}

/// Builds the rsync exclusion for a cache mounted below the remote destination.
///
/// Returns `None` when the mount is not below `remote_path` or is the
/// destination itself. Rsync reads the result as a filter pattern, so the
/// literal wildcard characters are escaped; otherwise a mount such as
/// `cache[1]` would protect a different name and leave the real cache exposed
/// to `--delete`.
fn cache_exclusion(volume_mount_path: &str, remote_path: &Utf8Path) -> Option<String> {
    let workspace = format!("{}/", remote_path.as_str().trim_end_matches('/'));
    let relative = volume_mount_path
        .strip_prefix(&workspace)
        .filter(|relative| !relative.is_empty())?
        .trim_end_matches('/');
    // Rsync only treats a backslash as an escape while wildcard matching is
    // active. Without a wildcard, escaping it would make the pattern match two
    // backslashes; with one, it must be escaped or a literal backslash before
    // a letter would be read as an escape.
    let has_wildcard = relative.contains(['*', '?', '[']);
    let escaped = if has_wildcard {
        relative
            .replace('\\', "\\\\")
            .replace('*', "\\*")
            .replace('?', "\\?")
            .replace('[', "\\[")
    } else {
        relative.to_owned()
    };
    Some(format!("/{escaped}"))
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
        Ok(Self { config, runner })
    }

    /// Returns a reference to the underlying configuration.
    #[must_use]
    pub const fn config(&self) -> &SyncConfig { &self.config }

    /// Runs git-aware rsync from `source` to the chosen destination.
    ///
    /// Both paths are passed to rsync as operands after a standalone `--`
    /// terminator, so a directory whose name begins with `-` is treated as a
    /// path rather than as an option. The terminator does not change how rsync
    /// interprets a colon in an operand: a local path containing `:` may still
    /// be read as `host:path`.
    ///
    /// # Errors
    ///
    /// Returns [`SyncError::MissingSource`] when the source directory is
    /// absent, or [`SyncError::CommandFailure`] if `rsync` returns a non-zero
    /// exit code.
    pub fn sync(&self, source: &Utf8Path, destination: &SyncDestination) -> Result<(), SyncError> {
        let args = self.build_rsync_args(source, destination)?;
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

    /// Builds the rsync argument list for one transfer.
    fn build_rsync_args(
        &self,
        source: &Utf8Path,
        destination: &SyncDestination,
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
        // or have its entries deleted, but the rest of the project must still
        // transfer normally. The exclusion belongs to the destination being
        // written, not to the configured workspace, so a sync to an unrelated
        // path does not drop a directory that happens to share the name.
        if let SyncDestination::Remote { path, .. } = destination
            && let Some(exclusion) = cache_exclusion(&self.config.volume_mount_path, path)
        {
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
                let remote_shell = self.build_remote_shell(*port, &DefaultEnv)?;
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

    /// Builds the `ssh` argument list for one remote command.
    ///
    /// # Errors
    ///
    /// Returns [`SyncError::HomeUnavailable`] when the configured identity
    /// file starts with `~/` and `HOME` cannot be decoded, because
    /// `ssh` would otherwise be handed the literal path `~/…` and fail for a
    /// reason the user cannot act on.
    fn build_ssh_args(
        &self,
        networking: &InstanceNetworking,
        remote_command: &str,
        env: &impl Env,
    ) -> Result<Vec<OsString>, SyncError> {
        let mut args = self.common_ssh_options(networking.ssh_port, env)?;
        args.push(OsString::from(format!(
            "{}@{}",
            self.config.ssh_user, networking.public_ip
        )));
        args.push(OsString::from(remote_command));
        Ok(args)
    }

    /// Builds the SSH options shared by `ssh` and the rsync remote shell.
    ///
    /// Reading `HOME` here, rather than inside the expansion, is what keeps
    /// [`expand_tilde_with_home`] free of I/O: this is the boundary that owns
    /// the process-environment lookup, and it reports the failure at the
    /// boundary instead of passing an unexpanded path down to `ssh`.
    ///
    /// # Errors
    ///
    /// Returns [`SyncError::HomeUnavailable`] when the identity file needs a
    /// `HOME` that `env` cannot decode; the error names the configured file
    /// so an undecodable environment is not mistaken for a missing key.
    fn common_ssh_options(&self, port: u16, env: &impl Env) -> Result<Vec<OsString>, SyncError> {
        let mut args = vec![OsString::from("-p"), OsString::from(port.to_string())];

        if let Some(ref identity_file) = self.config.ssh_identity_file {
            let home =
                home_from_env(env, identity_file).map_err(|source| SyncError::HomeUnavailable {
                    path: identity_file.clone(),
                    source,
                })?;
            let expanded = expand_tilde_with_home(identity_file, home.as_deref());
            args.push(OsString::from("-i"));
            args.push(OsString::from(expanded));
        }

        if self.config.ssh_batch_mode {
            args.push(OsString::from("-o"));
            args.push(OsString::from("BatchMode=yes"));
        }

        // Bound an unresponsive peer: a dead session is noticed within three
        // keepalive intervals instead of hanging the readiness or cloud-init
        // probe past its deadline.
        for option in [
            String::from("ConnectTimeout=15"),
            String::from("ServerAliveInterval=15"),
            String::from("ServerAliveCountMax=3"),
        ] {
            args.push(OsString::from("-o"));
            args.push(OsString::from(option));
        }

        if !self.config.ssh_strict_host_key_checking {
            args.push(OsString::from("-o"));
            args.push(OsString::from("StrictHostKeyChecking=no"));
        }

        if !self.config.ssh_known_hosts_file.trim().is_empty() {
            args.push(OsString::from("-o"));
            args.push(OsString::from(format!(
                "UserKnownHostsFile={}",
                self.config.ssh_known_hosts_file
            )));
        }

        Ok(args)
    }

    /// Builds the `--rsh` value rsync uses to reach the instance.
    ///
    /// The remote shell is one command string, so it shares the option set
    /// `ssh` itself receives rather than growing a second copy of it; the
    /// identity flag is therefore expanded here exactly as it is for `ssh`.
    ///
    /// # Errors
    ///
    /// Returns [`SyncError::HomeUnavailable`] for the same reason as
    /// [`Syncer::common_ssh_options`], because this delegates to it.
    fn build_remote_shell(&self, port: u16, env: &impl Env) -> Result<String, SyncError> {
        let opts = self
            .common_ssh_options(port, env)?
            .into_iter()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect::<Vec<_>>()
            .join(" ");
        Ok(format!("{} {}", self.config.ssh_bin, opts))
    }

    /// Wraps `remote_command` in the configured shell invocation.
    fn build_remote_command(&self, remote_command: &str, routing: &CacheRouting) -> String {
        remote_command::build_remote_command(&self.config, remote_command, routing)
    }
}

#[cfg(test)]
mod tests;
