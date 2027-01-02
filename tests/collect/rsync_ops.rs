//! Rsync handling for the filesystem-backed collection test double.
//!
//! By default the double copies bytes itself, which lets tests inject
//! corruption and failures deterministically. A test can instead switch it to
//! the installed `rsync` binary so the collection command shape is exercised
//! against a supported real rsync version. Either path maps the guarded `.`
//! source operand into the temporary guest root, emulates the `--rsync-path`
//! wrapper's root identity and declared-path checks, and reads the anchored
//! include rules for a declared-path transfer.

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
#[cfg(unix)]
use cap_std::fs_utf8::MetadataExt as _;
use mriya::sync::{CommandOutput, SyncError};

use super::{
    guest_tree::success,
    rsync_copy::{copy_entry, declared_path_from_filters},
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

/// The operands a double-mode transfer copies.
struct DoubleTransfer<'a> {
    /// Local destination directory.
    destination: &'a str,
    /// Optional declared path selected by the include filters.
    declared: Option<&'a str>,
    /// Root the source operand resolves into.
    source_root: &'a Utf8Path,
    /// Relative path when no declared-path filters are present.
    relative: &'a str,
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
    let rsync_path = rsync_path_argument(args);
    if let Some(rejection) = reject_guarded_source(&source_root, rsync_path, context) {
        return Ok(rejection);
    }
    let declared = declared_path_from_filters(args);
    if let Some(path) = declared.as_deref()
        && let Some(rejection) = reject_missing_declared(&source_root, path)
    {
        return Ok(rejection);
    }
    if let Some(rejection) = reject_symlink_prefix(&source_root, declared.as_deref()) {
        return Ok(rejection);
    }
    if let Some(rejection) = consume_simulated_failure(declared.is_some(), context) {
        return Ok(rejection);
    }
    if context.real_rsync.load(Ordering::SeqCst) {
        return run_real_rsync(args, context, source, &relative);
    }
    let transfer = DoubleTransfer {
        destination,
        declared: declared.as_deref(),
        source_root: &source_root,
        relative: &relative,
    };
    Ok(run_double_transfer(&transfer, context))
}

/// Extracts the `--rsync-path` argument value.
fn rsync_path_argument(args: &[OsString]) -> Option<&str> {
    let mut iter = args.iter().filter_map(|arg| arg.to_str());
    while let Some(arg) = iter.next() {
        if arg == "--rsync-path" {
            return iter.next();
        }
    }
    None
}

/// Extracts the root identity embedded in the rsync-path wrapper, when one is
/// present.
fn expected_identity_from_wrapper(wrapper: Option<&str>) -> Option<String> {
    let marker = "expected_root_identity=";
    let script = wrapper?;
    let rest = script.split_once(marker)?.1;
    // `shell_escape` wraps the script in single quotes and re-encodes embedded
    // quotes as `'\''`, so the escaped identity is surrounded by quoting
    // fragments. Identity values are always `<dev>:<inode>`, so a contiguous
    // digit-and-colon run is unambiguous.
    let begin = rest.find(|character: char| character.is_ascii_digit())?;
    let digits = rest.split_at_checked(begin)?.1;
    let end = digits
        .find(|character: char| !character.is_ascii_digit() && character != ':')
        .unwrap_or(digits.len());
    digits.get(..end).map(str::to_owned)
}

/// Computes the device and inode identity of a directory.
#[cfg(unix)]
fn root_identity(path: &Utf8Path) -> Option<String> {
    let dir = cap_std::fs_utf8::Dir::open_ambient_dir(path, cap_std::ambient_authority()).ok()?;
    let metadata = dir.dir_metadata().ok()?;
    Some(format!("{}:{}", metadata.dev(), metadata.ino()))
}

#[cfg(not(unix))]
fn root_identity(_path: &Utf8Path) -> Option<String> { None }

/// Emulates the guard, identity check and declared-path check of the remote
/// `--rsync-path` wrapper.
fn reject_guarded_source(
    source_root: &Utf8Path,
    wrapper: Option<&str>,
    context: &RsyncContext<'_>,
) -> Option<CommandOutput> {
    if source_root != context.workspace_root {
        return None;
    }
    if source_root.is_symlink() {
        return Some(CommandOutput {
            code: Some(42),
            stderr: String::from(
                "mriya: symbolic link component: the workspace root is a symbolic link",
            ),
            ..CommandOutput::default()
        });
    }
    let expected = expected_identity_from_wrapper(wrapper)?;
    let actual = root_identity(source_root)?;
    if actual != expected {
        return Some(CommandOutput {
            code: Some(42),
            stderr: String::from("mriya: workspace root changed"),
            ..CommandOutput::default()
        });
    }
    None
}

/// Rejects a declared path that does not exist below the workspace root.
fn reject_missing_declared(source_root: &Utf8Path, declared: &str) -> Option<CommandOutput> {
    let root =
        cap_std::fs_utf8::Dir::open_ambient_dir(source_root, cap_std::ambient_authority()).ok()?;
    match root.symlink_metadata(declared) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Some(CommandOutput {
            code: Some(23),
            stderr: format!(
                "rsync: link_stat \"{declared}\" failed: No such file or directory (2)"
            ),
            ..CommandOutput::default()
        }),
        _ => None,
    }
}

/// Emulates the wrapper's cumulative prefix symlink checks for a declared path.
fn reject_symlink_prefix(source_root: &Utf8Path, declared: Option<&str>) -> Option<CommandOutput> {
    let root =
        cap_std::fs_utf8::Dir::open_ambient_dir(source_root, cap_std::ambient_authority()).ok()?;
    let prefix = first_symlink_prefix(&root, declared?)?;
    Some(CommandOutput {
        code: Some(42),
        stderr: format!("mriya: symbolic link component: ./{prefix}"),
        ..CommandOutput::default()
    })
}

/// Returns the first cumulative prefix of `path` that is a symbolic link.
///
/// The walk stops at the first component that cannot be inspected, treating
/// it as the absence the wrapper's own prefix check reports separately.
fn first_symlink_prefix(root: &cap_std::fs_utf8::Dir, path: &str) -> Option<String> {
    let mut prefix = String::new();
    for component in path.split('/').filter(|part| !part.is_empty()) {
        push_component(&mut prefix, component);
        let metadata = root.symlink_metadata(&prefix).ok()?;
        if metadata.is_symlink() {
            return Some(prefix);
        }
    }
    None
}

/// Appends one path component to `prefix`, separating components with `/`.
fn push_component(prefix: &mut String, component: &str) {
    if !prefix.is_empty() {
        prefix.push('/');
    }
    prefix.push_str(component);
}

/// Consumes one scripted rsync failure for a declared-path call.
fn consume_simulated_failure(
    is_declared: bool,
    context: &RsyncContext<'_>,
) -> Option<CommandOutput> {
    if is_declared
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
fn run_double_transfer(transfer: &DoubleTransfer<'_>, context: &RsyncContext<'_>) -> CommandOutput {
    let DoubleTransfer {
        destination,
        declared,
        source_root,
        relative,
    } = *transfer;
    let destination_root = Utf8PathBuf::from(destination);
    let corrupt = context
        .corrupt
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone();
    let entry = declared.unwrap_or(relative);
    match copy_entry(source_root, &destination_root, entry, corrupt.as_deref()) {
        Ok(()) => success(),
        Err(message) => CommandOutput {
            code: Some(23),
            stderr: message,
            ..CommandOutput::default()
        },
    }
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
/// `guest_root/./`, preserving every production flag that affects the transfer.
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
        format!("{}/./", context.workspace_root.as_str())
    } else {
        let anchored = path_part.strip_prefix("/./").unwrap_or(path_part);
        format!("{}/./{}", context.guest_root.as_str(), anchored)
    }
}
