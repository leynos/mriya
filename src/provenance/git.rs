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
    let commit = match run_git(
        runner,
        source,
        &["rev-parse", "--verify", "HEAD"],
        "rev-parse",
    ) {
        Ok(output) => output.trim().to_owned(),
        Err(reason) => return GitProbe::unavailable(reason),
    };
    if commit.is_empty() {
        return GitProbe::unavailable(String::from("git rev-parse HEAD returned nothing"));
    }

    let status = match run_git(
        runner,
        source,
        &["status", "--porcelain=v1", "--untracked-files=all"],
        "status",
    ) {
        Ok(output) => output,
        // A status that could not be read is not an empty status: an empty one
        // would claim a clean tree the probe never established.
        Err(reason) => return GitProbe::unavailable(reason),
    };

    let root = match run_git(
        runner,
        source,
        &["rev-parse", "--show-toplevel"],
        "rev-parse",
    ) {
        Ok(output) => output.trim().to_owned(),
        Err(reason) => return GitProbe::unavailable(reason),
    };

    let dirty_paths = parse_dirty_paths(&status);
    GitProbe {
        identity: Some(GitIdentity {
            commit,
            dirty: !dirty_paths.is_empty(),
            dirty_count: dirty_paths.len(),
            dirty_paths,
            repository_root: relative_repository_root(source, Utf8Path::new(&root)),
        }),
        unavailable_reason: None,
    }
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

    match runner.run("git", &full_args) {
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

/// Extracts the paths from `git status --porcelain=v1` output.
///
/// Rename entries carry both names; the destination is the path that exists.
fn parse_dirty_paths(status: &str) -> Vec<String> {
    status
        .lines()
        .filter_map(|line| {
            let path = line.get(3..)?.trim();
            if path.is_empty() {
                return None;
            }
            let destination = path.rsplit(" -> ").next().unwrap_or(path);
            Some(destination.to_owned())
        })
        .collect()
}

/// Renders `root` relative to `source`, using `..` components where needed.
///
/// For example, a source at `/repo/tools/app` inside `/repo` yields `../..`,
/// and a source that is the repository root yields `.`.
fn relative_repository_root(source: &Utf8Path, root: &Utf8Path) -> String {
    let source_components = source.components().collect::<Vec<_>>();
    let root_components = root.components().collect::<Vec<_>>();
    let common = source_components
        .iter()
        .zip(root_components.iter())
        .take_while(|(left, right)| left == right)
        .count();

    let ups = source_components.len().saturating_sub(common);
    let mut parts = std::iter::repeat_n(String::from(".."), ups).collect::<Vec<_>>();
    parts.extend(root_components.iter().skip(common).map(ToString::to_string));
    if parts.is_empty() {
        String::from(".")
    } else {
        parts.join("/")
    }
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
        .run("git", &args)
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
