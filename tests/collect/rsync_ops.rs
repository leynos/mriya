//! Rsync handling for the filesystem-backed collection test double.
//!
//! By default the double copies bytes itself, which lets tests inject
//! corruption and failures deterministically. A test can instead switch it to
//! the installed `rsync` binary so the collection command shape is exercised
//! against a supported real rsync version. Either path maps the guarded `.`
//! source operand into the temporary guest root (checking that the workspace
//! root is still a non-symlink directory) and reads the temporary
//! `--files-from` list for a declared-path transfer.

use std::{
    ffi::OsString,
    process::Command,
    sync::{
        Arc,
        Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
};

use camino::{Utf8Path, Utf8PathBuf};
use mriya::sync::{CommandOutput, SyncError};

use super::{
    guest_tree::success,
    rsync_copy::{copy_entry, read_files_from},
};

/// Shared state and paths the rsync handler needs.
pub(super) struct RsyncContext<'a> {
    /// Temporary directory standing in for the guest filesystem.
    pub(super) guest_root: &'a Utf8Path,
    /// Workspace directory inside the guest root.
    pub(super) workspace_root: &'a Utf8Path,
    /// Remaining injected rsync failures.
    pub(super) fail_rsync_for: &'a Arc<AtomicUsize>,
    /// Relative path whose byte is flipped on copy.
    pub(super) corrupt: &'a Arc<Mutex<Option<String>>>,
    /// Number of rsync invocations recorded.
    pub(super) rsync_calls: &'a Arc<AtomicUsize>,
    /// Whether rsync invocations run the installed binary.
    pub(super) real_rsync: &'a Arc<AtomicBool>,
}

/// Handles one rsync invocation.
pub(super) fn handle_rsync(
    args: &[OsString],
    context: &RsyncContext<'_>,
) -> Result<CommandOutput, SyncError> {
    context.rsync_calls.fetch_add(1, Ordering::SeqCst);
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
    let (source_root, relative) = map_source(source, context).ok_or_else(|| SyncError::Spawn {
        program: String::from("rsync"),
        message: format!("cannot map source operand: {source}"),
    })?;
    if let Some(rejection) = reject_guarded_source(&source_root, context) {
        return Ok(rejection);
    }
    let files_from = files_from_argument(args);
    if let Some(rejection) = consume_simulated_failure(files_from, context) {
        return Ok(rejection);
    }
    if context.real_rsync.load(Ordering::SeqCst) {
        return run_real_rsync(args, context, source, &relative);
    }
    let transfer = DoubleTransfer {
        destination,
        files_from,
        source_root: &source_root,
        relative: &relative,
    };
    run_double_transfer(&transfer, context)
}

/// The operands a double-mode transfer copies.
struct DoubleTransfer<'a> {
    /// Local destination directory.
    destination: &'a str,
    /// Optional `--files-from` list path.
    files_from: Option<&'a str>,
    /// Root the source operand resolves into.
    source_root: &'a Utf8Path,
    /// Relative path when no files-from list is present.
    relative: &'a str,
}

/// Rejects a transfer whose guarded workspace root has been replaced by a
/// symlink.
fn reject_guarded_source(
    source_root: &Utf8Path,
    context: &RsyncContext<'_>,
) -> Option<CommandOutput> {
    if source_root == context.workspace_root && source_root.is_symlink() {
        return Some(CommandOutput {
            code: Some(12),
            stderr: String::from(
                "mriya: symbolic link component: the workspace root is a symbolic link",
            ),
            ..CommandOutput::default()
        });
    }
    None
}

/// Consumes one scripted rsync failure for a files-from call.
fn consume_simulated_failure(
    files_from: Option<&str>,
    context: &RsyncContext<'_>,
) -> Option<CommandOutput> {
    if files_from.is_some()
        && context
            .fail_rsync_for
            .try_update(Ordering::SeqCst, Ordering::SeqCst, |remaining| {
                remaining.checked_sub(1)
            })
            .is_ok()
    {
        return Some(CommandOutput {
            code: Some(23),
            stderr: String::from("rsync: simulated connection reset"),
            ..CommandOutput::default()
        });
    }
    None
}

/// Copies the requested paths with the double's own byte-copy implementation.
fn run_double_transfer(
    transfer: &DoubleTransfer<'_>,
    context: &RsyncContext<'_>,
) -> Result<CommandOutput, SyncError> {
    let DoubleTransfer {
        destination,
        files_from,
        source_root,
        relative,
    } = *transfer;
    let destination_root = Utf8PathBuf::from(destination);
    let corrupt = context
        .corrupt
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone();
    if let Some(list_path) = files_from {
        let entries =
            read_files_from(Utf8Path::new(list_path)).map_err(|message| SyncError::Spawn {
                program: String::from("fs-runner"),
                message,
            })?;
        for entry in entries {
            if let Err(message) =
                copy_entry(source_root, &destination_root, &entry, corrupt.as_deref())
            {
                return Ok(CommandOutput {
                    code: Some(23),
                    stderr: message,
                    ..CommandOutput::default()
                });
            }
        }
        return Ok(success());
    }
    match copy_entry(source_root, &destination_root, relative, corrupt.as_deref()) {
        Ok(()) => Ok(success()),
        Err(message) => Ok(CommandOutput {
            code: Some(23),
            stderr: message,
            ..CommandOutput::default()
        }),
    }
}

/// Extracts the path from a `--files-from=<path>` argument.
fn files_from_argument(args: &[OsString]) -> Option<&str> {
    args.iter()
        .filter_map(|arg| arg.to_str())
        .find_map(|arg| arg.strip_prefix("--files-from="))
}

/// Runs the installed `rsync` with the source operand rewritten into the
/// temporary guest root while keeping every production option in place.
fn run_real_rsync(
    args: &[OsString],
    context: &RsyncContext<'_>,
    source: &str,
    _relative: &str,
) -> Result<CommandOutput, SyncError> {
    let rewritten = rewrite_real_rsync_args(args, context, source);
    let output = Command::new("rsync")
        .args(&rewritten)
        .output()
        .map_err(|error| SyncError::Spawn {
            program: String::from("rsync"),
            message: format!(
                concat!(
                    "the real-rsync collection test needs an rsync binary on PATH ",
                    "(install rsync, for example with `sudo apt-get install rsync`): {error}"
                ),
                error = error
            ),
        })?;
    Ok(CommandOutput {
        code: output.status.code(),
        stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
        ..CommandOutput::default()
    })
}

/// Rewrites the remote source operand and drops the transport guards from a
/// real rsync call so it runs locally against the temporary guest root.
///
/// The source is `.` and the rsync-path guard carries the normalized root. The
/// double removes `--rsh` and `--rsync-path` and rewrites `host:.` to
/// `guest_root/.`, preserving every production flag that affects the transfer.
fn rewrite_real_rsync_args(
    args: &[OsString],
    context: &RsyncContext<'_>,
    source: &str,
) -> Vec<OsString> {
    let local_source = local_source_for(source, context);
    let mut rewritten = Vec::with_capacity(args.len());
    let mut skip_next = false;
    for argument in args {
        if skip_next {
            skip_next = false;
            continue;
        }
        let Some(text) = argument.to_str() else {
            rewritten.push(argument.clone());
            continue;
        };
        if text == "--rsh" || text == "--rsync-path" {
            skip_next = true;
            continue;
        }
        if text == source {
            rewritten.push(OsString::from(&local_source));
        } else {
            rewritten.push(argument.clone());
        }
    }
    rewritten
}

/// Maps a guarded `.` or absolute `/./` source operand to its guest root and
/// relative path.
fn map_source(source: &str, context: &RsyncContext<'_>) -> Option<(Utf8PathBuf, String)> {
    let (_, path_part) = source.split_once(':')?;
    if path_part == "." {
        return Some((context.workspace_root.to_path_buf(), String::new()));
    }
    let anchored = path_part.strip_prefix("/./")?;
    if anchored.is_empty() {
        return None;
    }
    Some((context.guest_root.to_path_buf(), anchored.to_owned()))
}

/// Builds the local source operand for the real `rsync` double.
fn local_source_for(source: &str, context: &RsyncContext<'_>) -> String {
    if source.ends_with(':') {
        return format!("{}/.", context.workspace_root.as_str());
    }
    let Some((_, path_part)) = source.split_once(':') else {
        return format!("{}/.", context.workspace_root.as_str());
    };
    if path_part == "." {
        format!("{}/.", context.workspace_root.as_str())
    } else {
        let anchored = path_part.strip_prefix("/./").unwrap_or(path_part);
        format!("{}/./{}", context.guest_root.as_str(), anchored)
    }
}
