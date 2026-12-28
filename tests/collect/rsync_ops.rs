//! Rsync handling for the filesystem-backed collection test double.
//!
//! By default the double copies bytes itself, which lets tests inject
//! corruption and failures deterministically. A test can instead switch it to
//! the installed `rsync` binary so the collection command shape is exercised
//! against a supported real rsync version. Either path maps the remote
//! operand's `<remote_path>/./` prefix into the temporary guest root.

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

use super::guest_tree::{copy_relative, success, unescape_glob, workspace_prefixes};

/// Shared state and paths the rsync handler needs.
pub(super) struct RsyncContext<'a> {
    /// Temporary directory standing in for the guest filesystem.
    pub(super) guest_root: &'a Utf8Path,
    /// Configured remote workspace path.
    pub(super) remote_path: &'a str,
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
    let Some((source_root, relative)) = map_source(source, context.remote_path, context.guest_root)
    else {
        return Err(SyncError::Spawn {
            program: String::from("rsync"),
            message: format!("cannot map source operand: {source}"),
        });
    };
    // Injected failures apply to the declared-path transfers, not the
    // digest-listing fetch, so a retry test can fail exactly the transfer.
    let is_digest_fetch = relative.starts_with("tmp/mriya-collect-");
    if !is_digest_fetch
        && context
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
    if context.real_rsync.load(Ordering::SeqCst) {
        return run_real_rsync(args, context, source, &relative);
    }
    let destination_root = Utf8PathBuf::from(*destination);
    let corrupt = context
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

/// Runs the installed `rsync` with the source operand rewritten into the
/// temporary guest root while keeping every production option in place.
fn run_real_rsync(
    args: &[OsString],
    context: &RsyncContext<'_>,
    source: &str,
    relative: &str,
) -> Result<CommandOutput, SyncError> {
    let local_source = format!("{}/./{}", context.guest_root.as_str(), relative);
    let rewritten: Vec<OsString> = args
        .iter()
        .map(|argument| {
            if argument.to_str() == Some(source) {
                OsString::from(&local_source)
            } else {
                argument.clone()
            }
        })
        .collect();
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

/// Maps `source` (a `host:path` operand) to the guest root and the path to
/// mirror below the destination.
///
/// The remote rsync expands backslash escapes under `-s`, so the double
/// unescapes `*`, `?` and `[` back to their literal names before copying.
fn map_source(
    source: &str,
    remote_path: &str,
    guest_root: &Utf8Path,
) -> Option<(Utf8PathBuf, String)> {
    let (_, raw_path_part) = source.split_once(':')?;
    let path_part = unescape_glob(raw_path_part);
    for workspace in workspace_prefixes(remote_path) {
        if let Some(stripped) = path_part.strip_prefix(&workspace) {
            return Some((guest_root.to_path_buf(), stripped.to_owned()));
        }
    }
    // An anchored absolute guest path (`/./tmp/...`) mirrors its
    // post-anchor path; the guest root stands in for the guest filesystem.
    let without_anchor = path_part.strip_prefix("/./").unwrap_or(&path_part);
    let relative = without_anchor.trim_start_matches('/').to_owned();
    if relative.is_empty() {
        return None;
    }
    Some((guest_root.to_path_buf(), relative))
}
