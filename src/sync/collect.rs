//! Reverse rsync transfers that copy guest paths into a local directory.
//!
//! Collection uses a separate rsync shape from the forward workspace sync:
//! `-a -s --relative --safe-links --timeout=<seconds>` with no `--delete` and
//! no `.gitignore` filter. `-s` (`--secluded-args`) sends paths through the
//! rsync protocol rather than the remote shell; `--relative` with a `/./`
//! anchor mirrors the declared path below the destination; `--safe-links`
//! drops absolute and escaping symlinks. Collection connections carry their
//! own `ConnectTimeout` option, added only to this remote shell so a dropped
//! link fails promptly instead of hanging.

use std::{ffi::OsString, net::IpAddr};

use camino::Utf8Path;
use mockable::{DefaultEnv, Env};

use super::{
    BoundedRemoteCommand,
    CommandRunner,
    RemoteCommandOutput,
    SyncError,
    Syncer,
    ssh::SshCall,
};
use crate::backend::InstanceNetworking;

/// Seconds rsync waits on an I/O timeout during collection.
pub const COLLECTION_IO_TIMEOUT_SECONDS: u32 = 60;

/// Seconds SSH waits for a collection connection to establish.
pub const COLLECTION_CONNECT_TIMEOUT_SECONDS: u32 = 15;

/// Seconds a single bounded collection SSH command may run before it is
/// stopped.
///
/// The digest step and its directory setup and cleanup use this absolute
/// deadline so a stalled connection cannot block collection forever.
pub const COLLECTION_COMMAND_TIMEOUT_SECONDS: u32 = 60;

/// Builds the SSH options used by every collection connection.
///
/// The `ConnectTimeout` applies only to collection, so the forward workspace
/// sync keeps its existing remote-shell option set.
fn collection_ssh_options() -> [String; 2] {
    [
        String::from("-o"),
        format!("ConnectTimeout={COLLECTION_CONNECT_TIMEOUT_SECONDS}"),
    ]
}

/// The connection and environment one collection fetch uses.
///
/// Grouping the destination and the environment keeps the fetch builders
/// within the repository's argument budget, and states at one place which
/// environment supplies `HOME` for a `~/` SSH identity.
pub(crate) struct FetchContext<'a, E: Env + ?Sized> {
    /// How to reach the instance.
    pub(crate) networking: &'a InstanceNetworking,
    /// Environment supplying `HOME` for identity expansion.
    pub(crate) env: &'a E,
}

impl<'a> FetchContext<'a, DefaultEnv> {
    /// Builds a fetch context that reads `HOME` from the process environment.
    const fn default_for(networking: &'a InstanceNetworking) -> Self {
        Self {
            networking,
            env: &DefaultEnv,
        }
    }
}

impl<R: CommandRunner> Syncer<R> {
    /// Copies one declared path below the remote workspace into a local
    /// directory.
    ///
    /// The remote operand is anchored as `<normalized_remote_path>/./<relative_path>`
    /// so `--relative` recreates the declared path below `local_destination`.
    /// Lexical `.` components in `remote_path` are removed first, so a
    /// configured `/tmp/./workspace` still mirrors `results` at
    /// `<local_destination>/results` rather than under a spurious
    /// `workspace` directory.
    /// `local_destination` must already exist and be absolute; a local operand
    /// containing `:` would otherwise be read as a remote operand by rsync.
    ///
    /// # Parameters
    /// - `networking`: how to reach the live instance.
    /// - `relative_path`: path below the remote workspace to copy; a leading `./` is removed, any
    ///   trailing slash is kept so rsync's directory semantics are unchanged, and the path must not
    ///   be absolute.
    /// - `local_destination`: existing absolute local directory that receives the copied files.
    ///
    /// # Returns
    /// `Ok(())` once rsync has copied the path below `local_destination`.
    ///
    /// # Errors
    ///
    /// Returns [`SyncError::NonAbsoluteDestination`] when `local_destination`
    /// is not absolute, [`SyncError::HomeUnavailable`] when a `~/` identity
    /// cannot be expanded, or [`SyncError::CommandFailure`] when rsync exits
    /// non-zero (carrying the bounded stderr tail).
    ///
    /// # Examples
    ///
    /// ```ignore
    /// let syncer = Syncer::with_process_runner(config)?;
    /// syncer.fetch(&networking, "results", Utf8Path::new("/tmp/out"))?;
    /// ```
    pub fn fetch(
        &self,
        networking: &InstanceNetworking,
        relative_path: &str,
        local_destination: &Utf8Path,
    ) -> Result<(), SyncError> {
        let context = FetchContext::default_for(networking);
        self.fetch_with_context(&context, relative_path, local_destination)
    }

    /// Copies one declared path below the remote workspace, reading `HOME`
    /// from the context's environment for the `--rsh` identity.
    ///
    /// # Errors
    ///
    /// Returns the same failures as [`Syncer::fetch`].
    pub(crate) fn fetch_with_context<E: Env + ?Sized>(
        &self,
        context: &FetchContext<'_, E>,
        relative_path: &str,
        local_destination: &Utf8Path,
    ) -> Result<(), SyncError> {
        let remote_operand = build_collection_operand(&self.config().remote_path, relative_path);
        self.run_fetch(context, &remote_operand, local_destination)
    }

    /// Copies an absolute guest file into a local directory, preserving its
    /// path below the destination through a `/./` anchor.
    ///
    /// For example, `/tmp/list.sha256` lands at
    /// `<local_destination>/tmp/list.sha256`. Used to fetch a digest listing.
    /// `local_destination` must already exist and be absolute.
    ///
    /// # Parameters
    /// - `networking`: how to reach the live instance.
    /// - `remote_absolute`: absolute path of the guest file to copy.
    /// - `local_destination`: existing absolute local directory that receives the file below its
    ///   stripped guest path.
    ///
    /// # Returns
    /// `Ok(())` once rsync has copied the file below `local_destination`.
    ///
    /// # Errors
    ///
    /// Returns the same failures as [`Syncer::fetch`].
    pub fn fetch_absolute(
        &self,
        networking: &InstanceNetworking,
        remote_absolute: &str,
        local_destination: &Utf8Path,
    ) -> Result<(), SyncError> {
        let context = FetchContext::default_for(networking);
        self.fetch_absolute_with_context(&context, remote_absolute, local_destination)
    }

    /// Copies an absolute guest file into a local directory, reading `HOME`
    /// from the context's environment for the `--rsh` identity.
    ///
    /// # Errors
    ///
    /// Returns the same failures as [`Syncer::fetch`].
    pub(crate) fn fetch_absolute_with_context<E: Env + ?Sized>(
        &self,
        context: &FetchContext<'_, E>,
        remote_absolute: &str,
        local_destination: &Utf8Path,
    ) -> Result<(), SyncError> {
        let stripped = remote_absolute.trim_start_matches('/');
        let remote_operand = format!("/./{stripped}");
        self.run_fetch(context, &remote_operand, local_destination)
    }

    /// Runs one collection command in the configured remote workspace inside
    /// an absolute deadline.
    ///
    /// The command is wrapped with the same working-directory prefix and
    /// cache-routing preamble as [`Syncer::run_remote`], and the SSH call
    /// carries the collection `ConnectTimeout`. The deadline bounds the local
    /// SSH process, so a stalled connection ends the attempt and lets the
    /// collector retry.
    ///
    /// # Parameters
    /// - `networking`: how to reach the live instance.
    /// - `call`: the workspace command and the absolute deadline that bounds it.
    /// - `env`: environment supplying `HOME` for a `~/` SSH identity.
    ///
    /// # Returns
    /// The captured remote command output.
    ///
    /// # Errors
    ///
    /// Propagates any failure to spawn or execute the SSH command, including
    /// [`SyncError::DeadlineExceeded`] when the child is stopped at the
    /// deadline.
    pub(crate) fn run_collection_command_until_with_env<E: Env + ?Sized>(
        &self,
        networking: &InstanceNetworking,
        call: &BoundedRemoteCommand<'_>,
        env: &E,
    ) -> Result<RemoteCommandOutput, SyncError> {
        let wrapped = self.build_remote_command(call.command);
        self.run_collection_raw_until_with_env(
            networking,
            &BoundedRemoteCommand {
                command: &wrapped,
                deadline: call.deadline,
            },
            env,
        )
    }

    /// Runs one bare collection command over SSH inside an absolute deadline.
    ///
    /// Used for the guest digest directory setup and cleanup, which need no
    /// workspace. The call carries the collection `ConnectTimeout` and the
    /// absolute deadline.
    ///
    /// # Parameters
    /// - `networking`: how to reach the live instance.
    /// - `call`: the raw command and the absolute deadline that bounds it.
    /// - `env`: environment supplying `HOME` for a `~/` SSH identity.
    ///
    /// # Returns
    /// The captured remote command output.
    ///
    /// # Errors
    ///
    /// Propagates any failure to spawn or execute the SSH command, including
    /// [`SyncError::DeadlineExceeded`] when the child is stopped at the
    /// deadline.
    pub(crate) fn run_collection_raw_until_with_env<E: Env + ?Sized>(
        &self,
        networking: &InstanceNetworking,
        call: &BoundedRemoteCommand<'_>,
        env: &E,
    ) -> Result<RemoteCommandOutput, SyncError> {
        let extra = collection_ssh_options();
        self.run_ssh(
            &SshCall::with_extra_options(networking, call.command, Some(call.deadline), &extra),
            env,
        )
    }

    /// Builds and runs one reverse rsync transfer.
    ///
    /// `remote_operand` is a path the guest rsync accepts, carrying a `/./`
    /// anchor when `--relative` should mirror part of it below the local
    /// destination. It is escaped before it reaches the remote rsync, because
    /// `-s` expands wildcard metacharacters on the guest otherwise.
    fn run_fetch<E: Env + ?Sized>(
        &self,
        context: &FetchContext<'_, E>,
        remote_operand: &str,
        local_destination: &Utf8Path,
    ) -> Result<(), SyncError> {
        let escaped = escape_remote_glob(remote_operand);
        let args = self.build_fetch_args(context, &escaped, local_destination)?;
        let output = self.runner.run(&self.config().rsync_bin, &args)?;
        if output.is_success() {
            return Ok(());
        }
        Err(SyncError::command_failure(
            &self.config().rsync_bin,
            output.code,
            output.stderr,
        ))
    }

    /// Builds the complete reverse-rsync argument vector.
    ///
    /// The `--` terminator follows every option and immediately precedes the
    /// two operands, so neither can be parsed as an option.
    fn build_fetch_args<E: Env + ?Sized>(
        &self,
        context: &FetchContext<'_, E>,
        remote_operand: &str,
        local_destination: &Utf8Path,
    ) -> Result<Vec<OsString>, SyncError> {
        if !local_destination.is_absolute() {
            return Err(SyncError::NonAbsoluteDestination {
                path: local_destination.to_path_buf(),
            });
        }
        let extra = collection_ssh_options();
        let remote_shell =
            self.build_remote_shell_with_extra(context.networking.ssh_port, &extra, context.env)?;
        let host = remote_host(context.networking.public_ip);
        let user = &self.config().ssh_user;
        Ok(vec![
            OsString::from("-a"),
            OsString::from("-s"),
            OsString::from("--relative"),
            OsString::from("--safe-links"),
            OsString::from(format!("--timeout={COLLECTION_IO_TIMEOUT_SECONDS}")),
            OsString::from("--rsh"),
            OsString::from(remote_shell),
            OsString::from("--"),
            OsString::from(format!("{user}@{host}:{remote_operand}")),
            OsString::from(local_destination.as_str()),
        ])
    }
}

/// Builds the rsync remote operand that mirrors `relative_path` below the
/// local destination through the `/./` anchor.
///
/// Lexical `.` components and repeated slashes in `remote_path` are removed
/// before the anchor is appended, because rsync treats the first `/./` as the
/// relative-path anchor. Normalising only here leaves `remote_path` unchanged
/// for ordinary sync and remote-command runs, while a workspace path such as
/// `/tmp/./workspace` still produces `/tmp/workspace/./results`. A relative
/// `.` workspace keeps the relative operand `././results`, and an absolute
/// root workspace produces `/./results`.
///
/// # Parameters
/// - `remote_path`: configured remote workspace path.
/// - `relative_path`: validated path below the workspace.
///
/// # Returns
/// The operand to place after `user@host:` in the reverse rsync call.
fn build_collection_operand(remote_path: &str, relative_path: &str) -> String {
    let normalized = normalize_workspace_path(remote_path);
    let base = normalized.trim_end_matches('/');
    let relative = relative_path.trim_start_matches("./");
    format!("{base}/./{relative}")
}

/// Removes empty and `.` components from a configured workspace path.
///
/// Absolute paths keep their leading slash, a relative path made only of `.`
/// components becomes `.`, and dots inside names such as `work.space` are
/// retained.
fn normalize_workspace_path(remote_path: &str) -> String {
    let is_absolute = remote_path.starts_with('/');
    let components: Vec<&str> = remote_path
        .split('/')
        .filter(|component| !component.is_empty() && *component != ".")
        .collect();
    if is_absolute {
        format!("/{}", components.join("/"))
    } else if components.is_empty() {
        String::from(".")
    } else {
        components.join("/")
    }
}

/// Renders an IP address for an rsync remote operand.
///
/// rsync splits `host:path` at the first colon, so an IPv6 address must be
/// enclosed in square brackets; an IPv4 address is left unchanged.
fn remote_host(ip: IpAddr) -> String {
    match ip {
        IpAddr::V4(address) => address.to_string(),
        IpAddr::V6(address) => format!("[{address}]"),
    }
}

/// Escapes rsync wildcard metacharacters so `--secluded-args` transfers the
/// literal path on the guest.
///
/// With `-s`, the remote rsync treats `*`, `?` and `[` in a source operand as
/// a glob pattern and expands it against the guest filesystem. Prefixing each
/// metacharacter with a backslash requests the literal name. A declared path
/// cannot contain a backslash (`CollectPath::parse` rejects it), so an escape
/// added here can never be confused with a literal backslash in the name.
fn escape_remote_glob(operand: &str) -> String {
    let mut escaped = String::with_capacity(operand.len());
    for character in operand.chars() {
        if matches!(character, '*' | '?' | '[') {
            escaped.push('\\');
        }
        escaped.push(character);
    }
    escaped
}
