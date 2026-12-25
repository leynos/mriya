//! Resolving configured remote paths on the guest before a transfer.
//!
//! A destination that looks safe lexically can still reach the cache mount
//! through a remote symlink or a parent-directory component. Before a mount
//! or transfer, the sync adapter asks the guest to canonicalise the paths, so
//! the run layer compares the paths rsync will actually write to.

use camino::{Utf8Component, Utf8Path, Utf8PathBuf};
use mockable::Env;
use shell_escape::unix::escape;

use super::{CommandRunner, SyncError, Syncer, WrapperOutcome};
use crate::backend::InstanceNetworking;

/// Returns `path` with `.` and `..` components resolved lexically.
///
/// A leading `..` on a relative path is kept because it names an ancestor the
/// path itself cannot resolve. Above an absolute root, `..` is clamped to the
/// root, matching how the guest resolves it.
pub(crate) fn normalize_path(path: &Utf8Path) -> Utf8PathBuf {
    let mut normalized = Utf8PathBuf::new();
    for component in path.components() {
        match component {
            Utf8Component::Prefix(prefix) => normalized.push(prefix.as_str()),
            Utf8Component::RootDir => normalized.push("/"),
            Utf8Component::CurDir => {}
            Utf8Component::ParentDir => match normalized.components().next_back() {
                Some(Utf8Component::Normal(_)) => {
                    normalized.pop();
                }
                Some(Utf8Component::RootDir | Utf8Component::Prefix(_)) => {}
                _ => normalized.push(".."),
            },
            Utf8Component::Normal(part) => normalized.push(part),
        }
    }
    normalized
}

/// Reports whether either normalized path equals or contains the other.
pub(crate) fn paths_overlap(first: &Utf8Path, second: &Utf8Path) -> bool {
    let normalized_first = normalize_path(first);
    let normalized_second = normalize_path(second);
    normalized_first == normalized_second
        || normalized_first.starts_with(&normalized_second)
        || normalized_second.starts_with(&normalized_first)
}

/// Program that canonicalises the guest paths.
const REALPATH_PROGRAM: &str = "realpath";

/// Builds the guest command that canonicalises `paths`.
///
/// `-m` accepts paths whose final components do not exist yet, which is the
/// case for a destination and a not-yet-created arm directory. `-z` separates
/// the results with NUL bytes so a path containing whitespace cannot be split
/// across lines.
fn resolve_paths_command(paths: &[&Utf8Path]) -> String {
    let operands = paths
        .iter()
        .map(|path| escape(path.as_str().into()).into_owned())
        .collect::<Vec<_>>()
        .join(" ");
    format!("{REALPATH_PROGRAM} -m -z -- {operands}")
}

/// Parses the NUL-separated paths `realpath` reported.
fn parse_resolved(stdout: &str, expected: usize) -> Result<Vec<Utf8PathBuf>, SyncError> {
    let resolved = stdout
        .split('\0')
        .filter(|part| !part.is_empty())
        .map(Utf8PathBuf::from)
        .collect::<Vec<_>>();
    if resolved.len() == expected {
        return Ok(resolved);
    }
    Err(SyncError::CommandFailure {
        program: REALPATH_PROGRAM.to_owned(),
        status: Some(0),
        status_text: String::from("unexpected output"),
        stderr: format!(
            "{REALPATH_PROGRAM} reported {} paths for {expected} operands",
            resolved.len()
        ),
    })
}

impl<R: CommandRunner> Syncer<R> {
    /// Canonicalises `paths` on the guest and returns them in the same order.
    ///
    /// For example, a destination `/work/link/baseline` whose `link` points
    /// at `/mriya` resolves to `/mriya/baseline`, letting a caller reject an
    /// overlap with the cache mount that a lexical comparison would miss.
    ///
    /// # Errors
    ///
    /// Returns [`SyncError::DeadlineExceeded`] when the guest wrapper stopped
    /// the call, or [`SyncError::CommandFailure`] when `realpath` failed or
    /// reported an unexpected number of paths.
    pub fn resolve_remote_paths(
        &self,
        networking: &InstanceNetworking,
        paths: &[&Utf8Path],
        env: &(impl Env + ?Sized),
    ) -> Result<Vec<Utf8PathBuf>, SyncError> {
        let command = resolve_paths_command(paths);
        let output = self.run_remote_raw_captured_with_env(networking, &command, env)?;
        match output.wrapper {
            WrapperOutcome::DeadlineExceeded => {
                return Err(SyncError::DeadlineExceeded {
                    program: REALPATH_PROGRAM.to_owned(),
                    stop_note: String::new(),
                });
            }
            WrapperOutcome::WrapperFailed => {
                return Err(SyncError::CommandFailure {
                    program: REALPATH_PROGRAM.to_owned(),
                    status: output.exit_code,
                    status_text: String::from("wrapper failed"),
                    stderr: format!("the guest deadline wrapper could not run {REALPATH_PROGRAM}"),
                });
            }
            WrapperOutcome::WorkloadFinished => {}
        }
        if output.exit_code == Some(0) {
            return parse_resolved(&output.stdout, paths.len());
        }
        let status_text = output
            .exit_code
            .map_or_else(|| String::from("unknown"), |code| code.to_string());
        Err(SyncError::CommandFailure {
            program: REALPATH_PROGRAM.to_owned(),
            status: output.exit_code,
            status_text,
            stderr: output.stderr,
        })
    }
}

#[cfg(test)]
#[path = "paths_tests.rs"]
mod tests;
