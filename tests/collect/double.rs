//! A filesystem-backed `CommandRunner` for collection tests.
//!
//! The double maps the guest workspace to a temporary directory and answers
//! the three commands a collection run issues:
//!
//! - the remote digest command (`find ./<path> ... sha256sum ... > <file>`), executed against the
//!   temporary guest tree with real `find` and `sha256sum`; the redirect target is redirected into
//!   the guest tree so parallel tests never share a host `/tmp` file;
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
use cap_std::{ambient_authority, fs_utf8::Dir};
use mriya::sync::{CommandOutput, CommandRunner, SyncError};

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
    /// # Errors
    ///
    /// Returns a spawn error if the temporary directory cannot be created.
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
    pub fn corrupt_on_transfer(&self, relative: &str) {
        *self
            .corrupt
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(relative.to_owned());
    }

    /// Number of rsync invocations so far.
    #[must_use]
    pub fn rsync_calls(&self) -> usize { self.rsync_calls.load(Ordering::SeqCst) }

    /// Handles one invocation.
    fn dispatch(&self, program: &str, args: &[OsString]) -> Result<CommandOutput, SyncError> {
        if program == "rsync" {
            return self.handle_rsync(args);
        }
        if program != "ssh" {
            return Ok(success());
        }
        let command = args.last().and_then(|arg| arg.to_str()).unwrap_or_default();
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
        if let Err(error) = self.ensure_guest_tmp() {
            return CommandOutput {
                code: Some(1),
                stderr: error.to_string(),
                ..CommandOutput::default()
            };
        }
        let guest_tmp = format!("{}/tmp", self.guest_root.as_str());
        // The ssh wrapper prefixes `cd <remote_path> && `; run the inner
        // command in the temporary guest root instead.
        let inner = command.split_once(" && ").map_or(command, |(_, rest)| rest);
        let redirected = inner.replace(DIGEST_PREFIX, &format!("{guest_tmp}/mriya-collect-"));
        let script = format!(
            "cd '{}' && {redirected}",
            self.guest_root.as_str().replace('\'', "'\\''")
        );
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
    fn map_source(&self, source: &str) -> Option<(Utf8PathBuf, String)> {
        let (_, path_part) = source.split_once(':')?;
        let workspace_prefix = format!("{}/./", self.remote_path.trim_end_matches('/'));
        if let Some(stripped) = path_part.strip_prefix(&workspace_prefix) {
            return Some((self.guest_root.clone(), stripped.to_owned()));
        }
        // An anchored absolute guest path (`/./tmp/...`) mirrors its
        // post-anchor path; the guest root stands in for the guest filesystem.
        let without_anchor = path_part.strip_prefix("/./").unwrap_or(path_part);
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

/// Opens the temporary guest root through a capability handle.
fn open_guest(root: &Utf8Path) -> Result<Dir, SyncError> {
    Dir::open_ambient_dir(root, ambient_authority()).map_err(|error| guest_error(&error))
}

/// Maps an I/O failure to a spawn error naming the fixture.
fn guest_error(error: &std::io::Error) -> SyncError {
    SyncError::Spawn {
        program: String::from("fs-runner"),
        message: error.to_string(),
    }
}

/// Copies `source_root.join(relative)` to `destination_root.join(relative)`.
fn copy_relative(
    source_root: &Utf8Path,
    destination_root: &Utf8Path,
    relative: &str,
    corrupt: Option<&str>,
) -> Result<(), String> {
    let source = source_root.join(relative);
    if !source.exists() {
        return Err(format!(
            "rsync: link_stat {relative} failed: No such file or directory"
        ));
    }
    let dest_dir = Dir::open_ambient_dir(destination_root, ambient_authority())
        .map_err(|error| format!("cannot open destination: {error}"))?;
    if source.is_file() {
        let source_parent = source.parent().unwrap_or_else(|| Utf8Path::new("."));
        let name = source.file_name().unwrap_or("file");
        let source_dir = Dir::open_ambient_dir(source_parent, ambient_authority())
            .map_err(|error| format!("cannot open {source_parent}: {error}"))?;
        let bytes = source_dir
            .read(name)
            .map_err(|error| format!("cannot read {relative}: {error}"))?;
        let copied = maybe_corrupt(bytes, relative, corrupt);
        if let Some(parent) = Utf8Path::new(relative).parent()
            && !parent.as_str().is_empty()
        {
            dest_dir
                .create_dir_all(parent)
                .map_err(|error| format!("cannot create {parent}: {error}"))?;
        }
        dest_dir
            .write(relative, &copied)
            .map_err(|error| format!("cannot write {relative}: {error}"))?;
        return Ok(());
    }
    if !relative.is_empty() {
        dest_dir
            .create_dir_all(relative)
            .map_err(|error| format!("cannot create directory {relative}: {error}"))?;
    }
    copy_dir_entries(&source, relative, corrupt, &dest_dir)
}

/// Recursively copies a directory's regular files and subdirectories.
fn copy_dir_entries(
    source: &Utf8Path,
    relative: &str,
    corrupt: Option<&str>,
    dest_dir: &Dir,
) -> Result<(), String> {
    let src_dir = Dir::open_ambient_dir(source, ambient_authority())
        .map_err(|error| format!("cannot open {source}: {error}"))?;
    for entry_result in src_dir
        .entries()
        .map_err(|error| format!("cannot read {source}: {error}"))?
    {
        let entry =
            entry_result.map_err(|error| format!("cannot read entry in {source}: {error}"))?;
        let file_type = entry
            .file_type()
            .map_err(|error| format!("cannot stat entry: {error}"))?;
        let name = entry
            .file_name()
            .map_err(|error| format!("entry name is not UTF-8: {error}"))?;
        let child_relative = if relative.is_empty() {
            name.clone()
        } else {
            format!("{relative}/{name}")
        };
        if file_type.is_dir() {
            dest_dir
                .create_dir_all(&child_relative)
                .map_err(|error| format!("cannot create {child_relative}: {error}"))?;
            copy_dir_entries(&source.join(&name), &child_relative, corrupt, dest_dir)?;
        } else if file_type.is_file() {
            let mut bytes = Vec::new();
            std::io::Read::read_to_end(
                &mut entry
                    .open()
                    .map_err(|error| format!("cannot open {child_relative}: {error}"))?,
                &mut bytes,
            )
            .map_err(|error| format!("cannot read {child_relative}: {error}"))?;
            let copied = maybe_corrupt(bytes, &child_relative, corrupt);
            dest_dir
                .write(&child_relative, &copied)
                .map_err(|error| format!("cannot write {child_relative}: {error}"))?;
        }
    }
    Ok(())
}

/// Flips the first byte of `bytes` when `relative` matches the corruption
/// hook. An empty file is replaced with a single byte so the corruption is
/// always observable.
fn maybe_corrupt(mut bytes: Vec<u8>, relative: &str, corrupt: Option<&str>) -> Vec<u8> {
    if corrupt != Some(relative) {
        return bytes;
    }
    if let Some(first) = bytes.first_mut() {
        *first ^= 0xff;
    } else {
        bytes.push(0xff);
    }
    bytes
}
