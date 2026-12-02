//! Reading Git provenance without requiring the remote host to have `.git`.
//!
//! Every command runs locally through the injected [`CommandRunner`], with the
//! directory passed as `git -C <dir>` rather than by changing the process
//! working directory. A probe failure is data, not an error: a source that is
//! not a repository still gets a tree digest, and the manifest records why Git
//! facts are absent.

use std::ffi::OsString;

use camino::Utf8Path;
use serde::{Deserialize, Serialize};

use super::ProvenanceError;
use crate::sync::CommandRunner;

/// Environment variables that can redirect Git away from the selected
/// directory. They are removed from every Git child process.
pub(super) const REPOSITORY_ENV: &[&str] = &[
    "GIT_DIR",
    "GIT_WORK_TREE",
    "GIT_INDEX_FILE",
    "GIT_OBJECT_DIRECTORY",
    "GIT_ALTERNATE_OBJECT_DIRECTORIES",
];

/// The Git facts recorded for one source tree.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GitIdentity {
    /// Commit that `HEAD` resolved to.
    pub commit: String,
    /// Whether the working tree had uncommitted or untracked changes.
    pub dirty: bool,
    /// Repository-relative or working-directory-relative paths Git reported.
    pub dirty_paths: Vec<String>,
    /// Number of entries in [`GitIdentity::dirty_paths`].
    pub dirty_count: usize,
    /// Repository root, rendered relative to the source directory.
    pub repository_root: String,
}

/// The outcome of probing a source for Git facts.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct GitProbe {
    /// The facts, present only when every command the record needs succeeded.
    pub identity: Option<GitIdentity>,
    /// Why the facts are absent; mutually exclusive with `identity`.
    pub unavailable_reason: Option<String>,
}

impl GitProbe {
    /// Builds a probe that found no usable Git identity.
    fn unavailable(reason: impl Into<String>) -> Self {
        Self {
            identity: None,
            unavailable_reason: Some(reason.into()),
        }
    }
}

/// Reads the commit, dirty state and repository root of `source`.
///
/// A source outside a repository, a missing `git` binary, or a status command
/// that cannot run all yield `identity: None` with a reason. The caller records
/// the reason instead of claiming a clean tree it never observed.
///
/// # Examples
///
/// ```
/// use camino::Utf8Path;
/// use mriya::{provenance::probe_git_identity, sync::ProcessCommandRunner};
///
/// let probe = probe_git_identity(&ProcessCommandRunner, Utf8Path::new("."));
/// // The repository this documentation builds in always has a HEAD.
/// assert!(probe.identity.is_some() || probe.unavailable_reason.is_some());
/// ```
#[must_use]
pub fn probe_git_identity<R: CommandRunner>(runner: &R, source: &Utf8Path) -> GitProbe {
    match collect_identity(runner, source) {
        Ok(identity) => GitProbe {
            identity: Some(identity),
            unavailable_reason: None,
        },
        Err(reason) => GitProbe::unavailable(reason),
    }
}

/// Collects every Git fact the record needs, stopping at the first failure.
fn collect_identity<R: CommandRunner>(
    runner: &R,
    source: &Utf8Path,
) -> Result<GitIdentity, String> {
    let commit = read_head(runner, source)?;
    let status = read_status(runner, source)?;
    confirm_head(runner, source, &commit)?;
    let repository_root = read_root(runner, source)?;
    let dirty_paths = parse_dirty_paths(&status);
    Ok(GitIdentity {
        commit,
        dirty: !dirty_paths.is_empty(),
        dirty_count: dirty_paths.len(),
        dirty_paths,
        repository_root,
    })
}

/// Reads the commit `HEAD` resolves to.
fn read_head<R: CommandRunner>(runner: &R, source: &Utf8Path) -> Result<String, String> {
    let commit = run_git(
        runner,
        source,
        &["rev-parse", "--verify", "HEAD"],
        "rev-parse",
    )?
    .trim()
    .to_owned();
    if commit.is_empty() {
        return Err(String::from("git rev-parse HEAD returned nothing"));
    }
    Ok(commit)
}

/// Reads the repository root relative to `source`.
///
/// The output carries a trailing slash for every non-root source, which is
/// trimmed so `.` and `..` read naturally in the manifest.
fn read_root<R: CommandRunner>(runner: &R, source: &Utf8Path) -> Result<String, String> {
    let root = run_git(runner, source, &["rev-parse", "--show-cdup"], "rev-parse")?;
    let trimmed = root.trim().trim_end_matches('/');
    if trimmed.is_empty() {
        Ok(String::from("."))
    } else {
        Ok(trimmed.to_owned())
    }
}

/// Reads the porcelain status used for the dirty-state facts.
///
/// A status that could not be read is an error, never an empty status: an
/// empty one would claim a clean tree the probe never established.
fn read_status<R: CommandRunner>(runner: &R, source: &Utf8Path) -> Result<String, String> {
    let status = run_git(
        runner,
        source,
        &[
            "status",
            "--porcelain=v1",
            "-z",
            "--untracked-files=all",
            "--ignore-submodules=none",
        ],
        "status",
    )?;
    if status.contains('\u{FFFD}') {
        return Err(String::from(
            "the dirty-state output contains a path that is not valid UTF-8",
        ));
    }
    Ok(status)
}

/// Re-reads HEAD and reports a mismatch with the first read.
///
/// A status read while another process changed the checkout describes the
/// other commit. Reading HEAD again is what makes that mismatch observable.
fn confirm_head<R: CommandRunner>(
    runner: &R,
    source: &Utf8Path,
    commit: &str,
) -> Result<(), String> {
    let confirmed = run_git(
        runner,
        source,
        &["rev-parse", "--verify", "HEAD"],
        "rev-parse",
    )?
    .trim()
    .to_owned();
    if confirmed == commit {
        return Ok(());
    }
    Err(format!(
        "HEAD changed while the dirty state was being read ({commit} -> {confirmed})"
    ))
}

/// Runs one `git -C <dir> ...` command and returns its standard output.
///
/// # Errors
///
/// Returns a human-readable reason when the command cannot start or exits
/// non-zero. The text names the operation so the manifest can explain which Git
/// fact is missing.
fn run_git<R: CommandRunner>(
    runner: &R,
    dir: &Utf8Path,
    args: &[&str],
    operation: &'static str,
) -> Result<String, String> {
    let mut full_args = Vec::with_capacity(args.len() + 2);
    full_args.push(OsString::from("-C"));
    full_args.push(OsString::from(dir.as_str()));
    full_args.extend(args.iter().map(OsString::from));

    match runner.run_captured_with_env("git", &full_args, REPOSITORY_ENV) {
        Ok(output) if output.is_success() => Ok(output.stdout),
        Ok(output) => {
            let stderr = output.stderr.trim();
            let detail = if stderr.is_empty() {
                output.code.map_or_else(
                    || String::from("no exit status"),
                    |code| format!("exited with status {code}"),
                )
            } else {
                stderr.to_owned()
            };
            Err(format!(
                "git {operation} in {dir} did not succeed: {detail}; \
                 the source may not be a Git repository"
            ))
        }
        Err(err) => Err(format!("git {operation} could not start: {err}")),
    }
}

/// Reports whether status flags describe a rename or copy entry.
fn is_rename_or_copy(flags: &str) -> bool { flags.contains('R') || flags.contains('C') }

/// Extracts the paths from NUL-delimited `git status --porcelain=v1 -z` output.
///
/// A rename or copy record is followed by a separate NUL-delimited destination
/// path, so both paths are recorded. Splitting on ` -> ` instead would split a
/// filename that itself contains that text.
fn parse_dirty_paths(status: &str) -> Vec<String> {
    let mut records = status.split('\0').filter(|record| !record.is_empty());
    let mut paths = Vec::new();
    while let Some(record) = records.next() {
        let Some(path) = record.get(3..) else {
            continue;
        };
        if path.is_empty() {
            continue;
        }
        paths.push(path.to_owned());
        let flags = record.get(..2).unwrap_or_default();
        if is_rename_or_copy(flags)
            && let Some(destination) = records.next().filter(|next| !next.is_empty())
        {
            paths.push(destination.to_owned());
        }
    }
    paths
}

/// Resolves `reference` in `repository` to a full commit identifier.
///
/// The `--end-of-options` marker keeps a reference that begins with `-` from
/// being read as a Git option. Such references are rejected before this runs,
/// so the marker is defence in depth rather than the only guard.
///
/// # Errors
///
/// Returns [`ProvenanceError::Git`] when Git cannot run, and
/// [`ProvenanceError::RefNotFound`] when the reference does not name a commit.
pub(super) fn resolve_commit<R: CommandRunner>(
    runner: &R,
    repository: &Utf8Path,
    reference: &str,
) -> Result<String, ProvenanceError> {
    let spec = format!("{reference}^{{commit}}");
    let args = vec![
        OsString::from("-C"),
        OsString::from(repository.as_str()),
        OsString::from("rev-parse"),
        OsString::from("--verify"),
        OsString::from("--end-of-options"),
        OsString::from(spec),
    ];
    let output = runner
        .run_captured_with_env("git", &args, REPOSITORY_ENV)
        .map_err(|err| ProvenanceError::Git {
            operation: "rev-parse",
            path: repository.to_path_buf(),
            message: err.to_string(),
        })?;

    if output.is_success() {
        let commit = output.stdout.trim().to_owned();
        if commit.is_empty() {
            return Err(ProvenanceError::RefNotFound {
                reference: reference.to_owned(),
                repository: repository.to_path_buf(),
                message: String::from("git rev-parse returned nothing"),
            });
        }
        return Ok(commit);
    }

    Err(ProvenanceError::RefNotFound {
        reference: reference.to_owned(),
        repository: repository.to_path_buf(),
        message: output.stderr.trim().to_owned(),
    })
}
