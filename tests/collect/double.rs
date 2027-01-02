//! A filesystem-backed `CommandRunner` for collection tests.
//!
//! The double maps the guest workspace to a temporary directory and answers
//! the three commands a collection run issues:
//!
//! - the guest digest directory setup and cleanup (`mkdir --` and `rm -rf --` on the per-run path),
//!   executed against the temporary guest tree;
//! - the remote digest command (a workspace-root `find` that rejects symlink components and hashes
//!   regular files through a no-follow `-execdir` program), executed against the temporary guest
//!   tree with real `find`, `dd`, `sha256sum`, and `realpath`; the listing path and per-run
//!   directory are redirected into the guest tree;
//! - an rsync transfer whose source operand is the workspace root, copying the declared path
//!   selected by its anchored include filters byte for byte into the local destination with an
//!   optional corruption hook;
//! - anything else (the SSH probe and remote commands) succeeds.
//!
//! The double rewrites the remote operand's `<remote_path>` prefix to the
//! temporary guest root, so the production rsync arguments are unchanged and
//! the double only redirects the transfer. Race hooks can replace a guest
//! directory with a symlink or another directory after the boundary check or
//! digest succeeds.

use std::{
    ffi::OsString,
    sync::{
        Arc,
        Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    time::Duration,
};

use camino::{Utf8Path, Utf8PathBuf};
use mriya::sync::{CommandOutput, CommandRunner, SyncError};

use super::{
    guest_command::{GuestCommandContext, run_guest_command},
    guest_tree::{
        guest_error,
        is_boundary_check,
        is_digest_cleanup,
        is_digest_command,
        is_digest_setup,
        open_guest,
        success,
    },
    race_hook::RaceHooks,
    rsync_ops::{RsyncContext, handle_rsync},
};

/// Configuration and state for the filesystem double.
#[derive(Clone)]
pub struct FsRunner {
    /// Remote workspace path used in the rsync operand.
    pub(super) remote_path: Arc<String>,
    /// Temporary directory standing in for the guest filesystem.
    pub(super) guest_root: Utf8PathBuf,
    /// Workspace directory inside the guest root.
    pub(super) workspace_root: Utf8PathBuf,
    /// Number of rsync calls to fail before succeeding.
    fail_rsync_for: Arc<AtomicUsize>,
    /// Whether every digest command fails.
    fail_digest: Arc<Mutex<bool>>,
    /// Relative path whose byte is flipped as it is copied.
    corrupt: Arc<Mutex<Option<String>>>,
    /// Artificial delay applied to each digest command.
    digest_delay: Arc<Mutex<Option<Duration>>>,
    /// Shell prelude prepended to each digest command.
    pub(super) digest_prelude: Arc<Mutex<Option<String>>>,
    /// Whether rsync invocations run the installed binary.
    real_rsync: Arc<AtomicBool>,
    /// Number of rsync invocations recorded.
    rsync_calls: Arc<AtomicUsize>,
    /// Scripted component replacements for boundary-race tests.
    pub(super) race: RaceHooks,
    /// Retained for the test's lifetime.
    _temp: Arc<tempfile::TempDir>,
}

impl FsRunner {
    /// Builds a double rooted at a fresh temporary guest directory.
    ///
    /// # Parameters
    /// - `remote_path`: the configured remote workspace path used in rsync operands.
    ///
    /// # Returns
    /// A runner whose guest files live under a fresh temporary directory that is
    /// removed when the runner is dropped.
    ///
    /// # Errors
    ///
    /// Returns a spawn error if the temporary directory cannot be created or
    /// its path is not valid UTF-8.
    pub fn new(remote_path: &str) -> Result<Self, SyncError> {
        let temp = tempfile::TempDir::new().map_err(|error| SyncError::Spawn {
            program: String::from("fs-runner"),
            message: error.to_string(),
        })?;
        let guest_root = Utf8PathBuf::from_path_buf(temp.path().to_path_buf()).map_err(|path| {
            SyncError::Spawn {
                program: String::from("fs-runner"),
                message: format!("guest root is not UTF-8: {}", path.display()),
            }
        })?;
        let workspace_root = guest_root.join("workspace");
        let guest = open_guest(&guest_root)?;
        guest
            .create_dir_all("workspace")
            .map_err(|error| guest_error(&error))?;
        Ok(Self {
            remote_path: Arc::new(remote_path.to_owned()),
            workspace_root,
            guest_root,
            _temp: Arc::new(temp),
            fail_rsync_for: Arc::new(AtomicUsize::new(0)),
            fail_digest: Arc::new(Mutex::new(false)),
            corrupt: Arc::new(Mutex::new(None)),
            digest_delay: Arc::new(Mutex::new(None)),
            digest_prelude: Arc::new(Mutex::new(None)),
            real_rsync: Arc::new(AtomicBool::new(false)),
            rsync_calls: Arc::new(AtomicUsize::new(0)),
            race: RaceHooks::default(),
        })
    }

    /// Writes `content` below the guest root at `relative`.
    ///
    /// # Parameters
    /// - `relative`: the path inside the guest tree; parent directories are created when absent.
    /// - `content`: the bytes to write.
    ///
    /// # Returns
    /// `Ok(())` once the file and its parent directories exist.
    ///
    /// # Errors
    ///
    /// Returns a spawn error if the file cannot be created.
    pub fn write_file(&self, relative: &str, content: &[u8]) -> Result<(), SyncError> {
        let dir = open_guest(&self.workspace_root)?;
        if let Some(parent) = Utf8Path::new(relative).parent()
            && !parent.as_str().is_empty()
        {
            dir.create_dir_all(parent)
                .map_err(|error| guest_error(&error))?;
        }
        dir.write(relative, content)
            .map_err(|error| guest_error(&error))
    }

    /// Makes the next `count` rsync calls fail with a non-zero status.
    ///
    /// # Parameters
    /// - `count`: how many declared-path transfers fail before one succeeds.
    pub fn fail_rsync_calls(&self, count: usize) {
        self.fail_rsync_for.store(count, Ordering::SeqCst);
    }

    /// Makes every digest command fail.
    pub fn fail_digest(&self) {
        *self
            .fail_digest
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = true;
    }

    /// Delays every digest command by `delay`, modelling a large artefact.
    ///
    /// # Parameters
    /// - `delay`: how long the digest command takes before it runs `sha256sum`.
    pub fn delay_digest(&self, delay: Duration) {
        *self
            .digest_delay
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(delay);
    }

    /// Makes rsync invocations run the installed `rsync` binary.
    ///
    /// The source operand is rewritten into the temporary guest root while
    /// every production option is preserved.
    pub fn use_real_rsync(&self) { self.real_rsync.store(true, Ordering::SeqCst); }

    /// Creates a symbolic link below the guest root at `relative`.
    ///
    /// # Parameters
    /// - `target`: the link target; a relative target is resolved from the link's parent directory.
    /// - `relative`: where to create the link, relative to the guest root.
    ///
    /// # Errors
    ///
    /// Returns a spawn error if the parent directory or the link cannot be
    /// created.
    #[cfg(not(windows))]
    pub fn symlink(&self, target: &str, relative: &str) -> Result<(), SyncError> {
        let dir = open_guest(&self.workspace_root)?;
        if let Some(parent) = Utf8Path::new(relative).parent()
            && !parent.as_str().is_empty()
        {
            dir.create_dir_all(parent)
                .map_err(|error| guest_error(&error))?;
        }
        dir.symlink_contents(target, relative)
            .map_err(|error| guest_error(&error))
    }

    /// Flips one byte of `relative` when rsync copies it.
    ///
    /// # Parameters
    /// - `relative`: the guest-relative file path to corrupt during transfer.
    pub fn corrupt_on_transfer(&self, relative: &str) {
        *self
            .corrupt
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(relative.to_owned());
    }

    /// Number of rsync invocations so far.
    ///
    /// # Returns
    /// The count of declared-path and digest-listing rsync calls recorded.
    #[must_use]
    pub fn rsync_calls(&self) -> usize { self.rsync_calls.load(Ordering::SeqCst) }

    /// Names of the per-run digest directories still present in the guest
    /// `tmp` tree.
    ///
    /// # Returns
    /// The directory names beginning with `mriya-collect-`, or an error when
    /// the guest `tmp` tree cannot be read.
    ///
    /// # Errors
    ///
    /// Returns a spawn error when the guest `tmp` directory cannot be opened or
    /// read.
    pub fn leftover_digest_directories(&self) -> Result<Vec<String>, SyncError> {
        let guest = open_guest(&self.guest_root)?;
        let mut leftovers = Vec::new();
        let entries = match guest.read_dir("tmp") {
            Ok(entries) => entries,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(leftovers),
            Err(error) => return Err(guest_error(&error)),
        };
        for item in entries {
            let entry = item.map_err(|error| guest_error(&error))?;
            let name = entry.file_name().map_err(|error| guest_error(&error))?;
            if name.starts_with("mriya-collect-") {
                leftovers.push(name);
            }
        }
        Ok(leftovers)
    }

    /// Handles one invocation.
    fn dispatch(&self, program: &str, args: &[OsString]) -> Result<CommandOutput, SyncError> {
        if program == "rsync" {
            let context = RsyncContext {
                guest_root: &self.guest_root,
                workspace_root: &self.workspace_root,
                fail_rsync_for: &self.fail_rsync_for,
                corrupt: &self.corrupt,
                rsync_calls: &self.rsync_calls,
                real_rsync: &self.real_rsync,
            };
            return handle_rsync(args, &context);
        }
        if program != "ssh" {
            return Ok(success());
        }
        let command = args.last().and_then(|arg| arg.to_str()).unwrap_or_default();
        self.dispatch_ssh(command)
    }

    /// Handles one guest SSH command and any configured race hook it triggers.
    fn dispatch_ssh(&self, command: &str) -> Result<CommandOutput, SyncError> {
        if is_digest_setup(command) || is_digest_cleanup(command) {
            return Ok(self.handle_guest_command(command));
        }
        if is_boundary_check(command) {
            return self.finish_boundary_check(command);
        }
        if is_digest_command(command) {
            return self.finish_digest_command(command);
        }
        Ok(success())
    }

    /// Applies post-precheck race hooks when the boundary check succeeds.
    fn finish_boundary_check(&self, command: &str) -> Result<CommandOutput, SyncError> {
        let output = self.handle_guest_command(command);
        if output.code == Some(0) {
            let guest = open_guest(&self.workspace_root)?;
            self.race
                .apply_after_precheck(&guest)
                .map_err(|error| guest_error(&error))?;
            let guest_parent = open_guest(&self.guest_root)?;
            self.race
                .apply_root_after_precheck(&guest_parent)
                .map_err(|error| guest_error(&error))?;
            self.race
                .apply_root_directory_after_precheck(&guest_parent)
                .map_err(|error| guest_error(&error))?;
        }
        Ok(output)
    }

    /// Applies post-digest race hooks when the digest walk succeeds.
    fn finish_digest_command(&self, command: &str) -> Result<CommandOutput, SyncError> {
        let output = self.handle_digest(command);
        if output.code == Some(0) {
            let guest = open_guest(&self.workspace_root)?;
            self.race
                .apply_after_digest(&guest)
                .map_err(|error| guest_error(&error))?;
            let guest_parent = open_guest(&self.guest_root)?;
            self.race
                .apply_root_after_digest(&guest_parent)
                .map_err(|error| guest_error(&error))?;
            self.race
                .apply_root_directory_after_digest(&guest_parent)
                .map_err(|error| guest_error(&error))?;
        }
        Ok(output)
    }

    /// Executes the digest command against the temporary guest tree.
    fn handle_digest(&self, command: &str) -> CommandOutput {
        if let Some(delay) = *self
            .digest_delay
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
        {
            std::thread::sleep(delay);
        }
        if *self
            .fail_digest
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
        {
            return CommandOutput {
                code: Some(127),
                stderr: String::from("sha256sum: command not found"),
                ..CommandOutput::default()
            };
        }
        if let Some(output) = self.run_digest_with_prelude(command) {
            return output;
        }
        self.handle_guest_command(command)
    }

    /// Builds the guest command context for this runner.
    pub(super) fn command_context(&self) -> GuestCommandContext<'_> {
        GuestCommandContext {
            guest_root: &self.guest_root,
            remote_path: self.remote_path.as_str(),
            workspace_root: &self.workspace_root,
        }
    }

    /// Runs a guest command with its guarded workspace root and
    /// `/tmp/mriya-collect-` paths rewritten into the temporary guest tree.
    fn handle_guest_command(&self, command: &str) -> CommandOutput {
        run_guest_command(&self.command_context(), command)
    }
}

impl CommandRunner for FsRunner {
    fn run(&self, program: &str, args: &[OsString]) -> Result<CommandOutput, SyncError> {
        self.dispatch(program, args)
    }

    fn run_until(
        &self,
        program: &str,
        args: &[OsString],
        deadline: std::time::Instant,
    ) -> Result<CommandOutput, SyncError> {
        super::deadline_dispatch::run_before(program, args, deadline, |target, command_args| {
            self.dispatch(target, command_args)
        })
    }

    fn run_captured(&self, program: &str, args: &[OsString]) -> Result<CommandOutput, SyncError> {
        self.dispatch(program, args)
    }

    fn run_captured_until(
        &self,
        program: &str,
        args: &[OsString],
        deadline: std::time::Instant,
    ) -> Result<CommandOutput, SyncError> {
        super::deadline_dispatch::run_before(program, args, deadline, |target, command_args| {
            self.dispatch(target, command_args)
        })
    }
}
