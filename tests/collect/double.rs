//! A filesystem-backed `CommandRunner` for collection tests.
//!
//! The double maps the guest workspace to a temporary directory and answers
//! the three commands a collection run issues:
//!
//! - the guest digest directory setup and cleanup (`mkdir --` and `rm -rf --` on the per-run path),
//!   executed against the temporary guest tree;
//! - the remote digest command (`find ./<path> ... sha256sum ... > <file>`), executed against the
//!   temporary guest tree with real `find` and `sha256sum`; the redirect target and the per-run
//!   directory are redirected into the guest tree, with the rewritten path shell-escaped, so
//!   parallel tests never share a host `/tmp` file and a temporary path containing spaces works;
//! - an rsync transfer whose source operand names the guest tree, copied byte for byte into the
//!   local destination with an optional corruption hook;
//! - anything else (the SSH probe and remote commands) succeeds.
//!
//! The double rewrites the remote operand's `<remote_path>/./` prefix to the
//! temporary guest root, so the production rsync arguments are unchanged and
//! the double only redirects the transfer.

use std::{
    ffi::OsString,
    process::Command,
    sync::{
        Arc,
        Mutex,
        atomic::{AtomicUsize, Ordering},
    },
};

use camino::{Utf8Path, Utf8PathBuf};
use mriya::sync::{CommandOutput, CommandRunner, SyncError};

use super::guest_tree::{
    copy_relative,
    guest_error,
    open_guest,
    unescape_glob,
    workspace_prefixes,
};

/// Host prefix of the guest digest listing path.
const DIGEST_PREFIX: &str = "/tmp/mriya-collect-";

/// Configuration and state for the filesystem double.
#[derive(Clone)]
pub struct FsRunner {
    /// Remote workspace path used in the rsync operand.
    remote_path: Arc<String>,
    /// Temporary directory standing in for the guest filesystem.
    guest_root: Utf8PathBuf,
    /// Scripted failures: the number of rsync calls to fail before succeeding.
    fail_rsync_for: Arc<AtomicUsize>,
    /// Scripted failure: fail every digest command.
    fail_digest: Arc<Mutex<bool>>,
    /// When set, flip one byte of this relative path as it is copied.
    corrupt: Arc<Mutex<Option<String>>>,
    /// Number of rsync invocations recorded.
    rsync_calls: Arc<AtomicUsize>,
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
        Ok(Self {
            remote_path: Arc::new(remote_path.to_owned()),
            guest_root,
            fail_rsync_for: Arc::new(AtomicUsize::new(0)),
            fail_digest: Arc::new(Mutex::new(false)),
            corrupt: Arc::new(Mutex::new(None)),
            rsync_calls: Arc::new(AtomicUsize::new(0)),
            _temp: Arc::new(temp),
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
        let dir = open_guest(&self.guest_root)?;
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
            return self.handle_rsync(args);
        }
        if program != "ssh" {
            return Ok(success());
        }
        let command = args.last().and_then(|arg| arg.to_str()).unwrap_or_default();
        if is_digest_setup(command) {
            return Ok(self.handle_guest_command(command, false));
        }
        if is_digest_cleanup(command) {
            return Ok(self.handle_guest_command(command, false));
        }
        if command.contains("find ") && command.contains("sha256sum") {
            return Ok(self.handle_digest(command));
        }
        Ok(success())
    }

    /// Executes the digest command against the temporary guest tree.
    fn handle_digest(&self, command: &str) -> CommandOutput {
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
        self.handle_guest_command(command, true)
    }

    /// Runs a guest command with its `/tmp/mriya-collect-` paths rewritten
    /// into the temporary guest tree.
    ///
    /// When `enter_workspace` is set, the command runs from the guest root so
    /// the relative `find ./<path>` target resolves inside the guest tree; the
    /// ssh wrapper's `cd <remote_path> &&` prefix is stripped first. The
    /// rewritten path prefix is single-quoted so a temporary root containing
    /// spaces remains one shell operand.
    fn handle_guest_command(&self, command: &str, enter_workspace: bool) -> CommandOutput {
        if let Err(error) = self.ensure_guest_tmp() {
            return CommandOutput {
                code: Some(1),
                stderr: error.to_string(),
                ..CommandOutput::default()
            };
        }
        let guest_tmp = format!("{}/tmp", self.guest_root.as_str());
        let redirected = rewrite_digest_paths(command, &guest_tmp);
        let script = if enter_workspace {
            format!(
                "cd {} && {redirected}",
                shell_quote(self.guest_root.as_str())
            )
        } else {
            redirected
        };
        match Command::new("sh").arg("-c").arg(script).output() {
            Ok(result) => CommandOutput {
                code: result.status.code(),
                stdout: String::new(),
                stderr: String::from_utf8_lossy(&result.stderr).into_owned(),
                ..CommandOutput::default()
            },
            Err(error) => CommandOutput {
                code: Some(127),
                stderr: error.to_string(),
                ..CommandOutput::default()
            },
        }
    }

    /// Ensures the guest `tmp` directory exists for digest listings.
    fn ensure_guest_tmp(&self) -> Result<(), SyncError> {
        open_guest(&self.guest_root)?
            .create_dir_all("tmp")
            .map_err(|error| guest_error(&error))
    }

    /// Copies a guest path tree into the local destination.
    fn handle_rsync(&self, args: &[OsString]) -> Result<CommandOutput, SyncError> {
        self.rsync_calls.fetch_add(1, Ordering::SeqCst);
        let operands: Vec<&str> = args
            .iter()
            .skip_while(|arg| arg.to_str() != Some("--"))
            .skip(1)
            .filter_map(|arg| arg.to_str())
            .collect();
        let [source, destination] = operands.as_slice() else {
            return Err(SyncError::Spawn {
                program: String::from("rsync"),
                message: String::from("expected two operands after --"),
            });
        };
        let Some((source_root, relative)) = self.map_source(source) else {
            return Err(SyncError::Spawn {
                program: String::from("rsync"),
                message: format!("cannot map source operand: {source}"),
            });
        };
        // Injected failures apply to the declared-path transfers, not the
        // digest-listing fetch, so a retry test can fail exactly the transfer.
        let is_digest_fetch = relative.starts_with("tmp/mriya-collect-");
        if !is_digest_fetch
            && self
                .fail_rsync_for
                .try_update(Ordering::SeqCst, Ordering::SeqCst, |remaining| {
                    remaining.checked_sub(1)
                })
                .is_ok()
        {
            return Ok(CommandOutput {
                code: Some(23),
                stderr: String::from("rsync: simulated connection reset"),
                ..CommandOutput::default()
            });
        }
        let destination_root = Utf8PathBuf::from(*destination);
        let corrupt = self
            .corrupt
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        match copy_relative(
            &source_root,
            &destination_root,
            &relative,
            corrupt.as_deref(),
        ) {
            Ok(()) => Ok(success()),
            Err(message) => Ok(CommandOutput {
                code: Some(23),
                stderr: message,
                ..CommandOutput::default()
            }),
        }
    }

    /// Maps `source` (a `host:path` operand) to the guest root and the path to
    /// mirror below the destination.
    ///
    /// The remote rsync expands backslash escapes under `-s`, so the double
    /// unescapes `*`, `?` and `[` back to their literal names before copying.
    fn map_source(&self, source: &str) -> Option<(Utf8PathBuf, String)> {
        let (_, raw_path_part) = source.split_once(':')?;
        let path_part = unescape_glob(raw_path_part);
        for workspace in workspace_prefixes(&self.remote_path) {
            if let Some(stripped) = path_part.strip_prefix(&workspace) {
                return Some((self.guest_root.clone(), stripped.to_owned()));
            }
        }
        // An anchored absolute guest path (`/./tmp/...`) mirrors its
        // post-anchor path; the guest root stands in for the guest filesystem.
        let without_anchor = path_part.strip_prefix("/./").unwrap_or(&path_part);
        let relative = without_anchor.trim_start_matches('/').to_owned();
        if relative.is_empty() {
            return None;
        }
        Some((self.guest_root.clone(), relative))
    }
}

impl CommandRunner for FsRunner {
    fn run(&self, program: &str, args: &[OsString]) -> Result<CommandOutput, SyncError> {
        self.dispatch(program, args)
    }
}

/// Builds a successful output.
fn success() -> CommandOutput {
    CommandOutput {
        code: Some(0),
        ..CommandOutput::default()
    }
}

/// Reports whether `command` is the guest digest directory setup command.
fn is_digest_setup(command: &str) -> bool { command.starts_with("mkdir -- /tmp/mriya-collect-") }

/// Reports whether `command` is the guest digest directory cleanup command.
fn is_digest_cleanup(command: &str) -> bool { command.starts_with("rm -rf -- /tmp/mriya-collect-") }

/// Rewrites each `/tmp/mriya-collect-` prefix in `command` to the guest tree.
///
/// The rewritten prefix is shell-escaped as one single-quoted operand; the
/// remaining suffix (`<run-id>/<index>.sha256`) contains only characters the
/// shell leaves untouched, so concatenating it after the quoted prefix yields
/// the intended absolute path.
fn rewrite_digest_paths(command: &str, guest_tmp: &str) -> String {
    let quoted = shell_quote(&format!("{guest_tmp}/mriya-collect-"));
    let inner = command.split_once(" && ").map_or(command, |(_, rest)| rest);
    inner.replace(DIGEST_PREFIX, &quoted)
}

/// Single-quotes `value` for a POSIX shell.
fn shell_quote(value: &str) -> String { format!("'{}'", value.replace('\'', "'\\''")) }
