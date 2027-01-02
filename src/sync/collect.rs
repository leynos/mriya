//! Reverse rsync transfers that copy guest paths into a local directory.
//!
//! Collection uses a separate rsync shape from the forward workspace sync:
//! `-a -r -s --relative --safe-links --include=<pattern> --exclude=*
//! --timeout=<seconds>` with no `--delete` and no `.gitignore` filter. `-s`
//! (`--secluded-args`) sends paths through the rsync protocol rather than the
//! remote shell; the source is `.` from a guarded workspace directory and the
//! declared path is selected by anchored include rules that exclude sibling
//! entries, so rsync never traverses an intermediate symlink component. The
//! remote `--rsync-path` guard rejects a symlinked or concurrently replaced
//! workspace root, verifies the root identity captured by the boundary check,
//! and changes directory through an open descriptor, so a replaced root cannot
//! redirect the sender either. `--relative` mirrors the declared path below
//! the destination; `--safe-links` drops absolute and escaping symlinks.
//! Collection connections carry their own `ConnectTimeout` option, added only
//! to this remote shell so a dropped link fails promptly instead of hanging.

use std::{ffi::OsString, time::Instant};

use camino::Utf8Path;
use mockable::{DefaultEnv, Env};

use super::{
    BoundedRemoteCommand,
    CommandRunner,
    RemoteCommandOutput,
    SyncError,
    Syncer,
    collect_operand::{
        collection_filter_rules,
        collection_workspace_root,
        ensure_destination_available,
        escape_remote_glob,
        remote_host,
    },
    ssh::SshCall,
};
use crate::backend::InstanceNetworking;

/// Seconds rsync waits on an I/O timeout during collection.
pub const COLLECTION_IO_TIMEOUT_SECONDS: u32 = 60;

/// Seconds SSH waits for a collection connection to establish.
pub const COLLECTION_CONNECT_TIMEOUT_SECONDS: u32 = 15;

/// Seconds a short collection SSH command may run before it is stopped.
///
/// The guest digest directory setup, the workspace boundary check and cleanup
/// use this absolute deadline. The digest command has its own configurable
/// [`CollectionPolicy::digest_timeout`](crate::collect::CollectionPolicy)
/// because a healthy hash of a large artefact may legitimately take longer
/// than this budget.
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

/// The operands and optional guards of one reverse rsync transfer.
struct TransferSpec<'a> {
    /// Remote path handed to rsync, escaped for `-s` before it reaches the
    /// remote shell.
    remote_operand: &'a str,
    /// Existing absolute local directory that receives the copied files.
    local_destination: &'a Utf8Path,
    /// Declared path below the workspace root selected by anchored include
    /// rules, when the transfer is a declared-path fetch.
    declared_path: Option<&'a str>,
    /// Guarded `--rsync-path` wrapper that anchors the remote sender at the
    /// workspace root, when the source is `.`.
    remote_rsync_path: Option<&'a str>,
}

/// The connection, environment, and root identity one collection fetch uses.
///
/// Grouping the destination, environment, and identity keeps the fetch
/// builders within the repository's argument budget, and states at one place
/// which environment supplies `HOME` for a `~/` SSH identity and which root
/// identity the transfer wrapper verifies.
pub(crate) struct FetchContext<'a, E: Env + ?Sized> {
    /// How to reach the instance.
    pub(crate) networking: &'a InstanceNetworking,
    /// Environment supplying `HOME` for identity expansion.
    pub(crate) env: &'a E,
    /// Workspace root identity captured by the boundary check, when known.
    pub(crate) root_identity: Option<&'a str>,
}

impl<'a> FetchContext<'a, DefaultEnv> {
    /// Builds a fetch context that reads `HOME` from the process environment.
    const fn default_for(networking: &'a InstanceNetworking) -> Self {
        Self {
            networking,
            env: &DefaultEnv,
            root_identity: None,
        }
    }
}

/// A collection workspace command, deadline, and optional root identity.
///
/// Grouping these fields keeps the bounded collection command builder within
/// the repository's argument budget while letting the guest verify that the
/// workspace root is the same directory the boundary check inspected.
pub(crate) struct CollectionWorkspaceCommand<'a> {
    /// Command to run inside the guarded workspace root.
    pub(crate) command: &'a str,
    /// Absolute deadline that bounds the local SSH process.
    pub(crate) deadline: Instant,
    /// Root identity captured by the boundary check, when known.
    pub(crate) root_identity: Option<&'a str>,
}

impl<R: CommandRunner> Syncer<R> {
    /// Copies one declared path below the remote workspace into a local
    /// directory.
    ///
    /// The remote sender starts at `.` after its `--rsync-path` wrapper has
    /// opened the normalized workspace root and checked it is still the same
    /// non-symlink directory. Anchored include rules select `relative_path` and
    /// exclude everything else, so a configured `/tmp/./workspace` still
    /// mirrors `results` at `<local_destination>/results`. Because rsync walks
    /// from the workspace root, an intermediate symlink component cannot be
    /// followed outside the workspace, and a replaced root is rejected.
    /// `local_destination` must already exist and be absolute; a local operand
    /// containing `:` would otherwise be read as a remote operand by rsync.
    ///
    /// # Errors
    ///
    /// Returns [`SyncError::NonAbsoluteDestination`] when `local_destination`
    /// is not absolute, [`SyncError::HomeUnavailable`] when a `~/` identity
    /// cannot be expanded, or [`SyncError::CommandFailure`] when rsync exits
    /// non-zero (carrying the bounded stderr tail).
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
    /// Returns the same failures as [`Syncer::fetch`], plus
    /// [`SyncError::DestinationUnavailable`] when `local_destination` cannot
    /// be opened.
    pub(crate) fn fetch_with_context<E: Env + ?Sized>(
        &self,
        context: &FetchContext<'_, E>,
        relative_path: &str,
        local_destination: &Utf8Path,
    ) -> Result<(), SyncError> {
        if !local_destination.is_absolute() {
            return Err(SyncError::NonAbsoluteDestination {
                path: local_destination.to_path_buf(),
            });
        }
        ensure_destination_available(local_destination)?;
        let workspace_root = collection_workspace_root(&self.config().remote_path);
        let declared_path = relative_path.strip_prefix("./").unwrap_or(relative_path);
        let guard = super::remote_command::RootGuard::new(&workspace_root, context.root_identity);
        let remote_rsync_path = super::remote_command::workspace_rsync_path(
            &guard,
            Some(super::remote_command::DeclaredPath::new(declared_path)),
        );
        let spec = TransferSpec {
            remote_operand: ".",
            local_destination,
            declared_path: Some(relative_path),
            remote_rsync_path: Some(&remote_rsync_path),
        };
        self.run_fetch(context, &spec)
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
        let spec = TransferSpec {
            remote_operand: &remote_operand,
            local_destination,
            declared_path: None,
            remote_rsync_path: None,
        };
        self.run_fetch(context, &spec)
    }

    /// Runs one collection command in the configured remote workspace inside
    /// an absolute deadline.
    ///
    /// The command is anchored at the guarded workspace root with the same
    /// cache-routing preamble as [`Syncer::run_remote`], and the SSH call
    /// carries the collection `ConnectTimeout`. The guard opens the root and
    /// rejects a symlinked or replaced root before running the command. The
    /// deadline bounds the local SSH process, so a stalled connection ends the
    /// attempt and lets the collector retry.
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
        call: &CollectionWorkspaceCommand<'_>,
        env: &E,
    ) -> Result<RemoteCommandOutput, SyncError> {
        let workspace_root = collection_workspace_root(&self.config().remote_path);
        let guard = super::remote_command::RootGuard::new(&workspace_root, call.root_identity);
        let wrapped = super::remote_command::build_guarded_remote_command_with_identity(
            self.config(),
            &guard,
            call.command,
        );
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
            &SshCall::with_extra_options(networking, call.command, Some(call.deadline), &extra)
                .capture_only(),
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
        spec: &TransferSpec<'_>,
    ) -> Result<(), SyncError> {
        let escaped = escape_remote_glob(spec.remote_operand);
        let args = self.build_fetch_args(context, &escaped, spec)?;
        let output = self.runner.run_captured(&self.config().rsync_bin, &args)?;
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
        spec: &TransferSpec<'_>,
    ) -> Result<Vec<OsString>, SyncError> {
        let local_destination = spec.local_destination;
        let extra = collection_ssh_options();
        let remote_shell =
            self.build_remote_shell_with_extra(context.networking.ssh_port, &extra, context.env)?;
        let host = remote_host(context.networking.public_ip);
        let user = &self.config().ssh_user;
        let mut args = vec![
            OsString::from("-a"),
            OsString::from("-s"),
            OsString::from("--relative"),
            OsString::from("--safe-links"),
        ];
        if let Some(path) = spec.declared_path {
            args.push(OsString::from("-r"));
            args.extend(
                collection_filter_rules(path)
                    .into_iter()
                    .map(OsString::from),
            );
        }
        args.push(OsString::from(format!(
            "--timeout={COLLECTION_IO_TIMEOUT_SECONDS}"
        )));
        if let Some(rsync_path) = spec.remote_rsync_path {
            args.push(OsString::from("--rsync-path"));
            args.push(OsString::from(rsync_path));
        }
        args.extend([
            OsString::from("--rsh"),
            OsString::from(remote_shell),
            OsString::from("--"),
            OsString::from(format!("{user}@{host}:{remote_operand}")),
            OsString::from(local_destination.as_str()),
        ]);
        Ok(args)
    }
}
