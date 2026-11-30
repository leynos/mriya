//! Freezing a source into a private staged tree.
//!
//! Staging serves two purposes. It lets the digest describe the exact bytes a
//! remote transfer will send rather than a Git object that may differ from the
//! working tree, and it lets a ref arm exist without checking anything out over
//! the caller's working tree.
//!
//! A staged working tree is a copy, not a point-in-time snapshot: a file can
//! still change between the copy and the transfer, but the digest then
//! describes what was copied rather than a claim about later edits.

use std::ffi::OsString;

use camino::{Utf8Path, Utf8PathBuf};
use tempfile::{Builder, TempDir};

use super::{
    digest_tree,
    git::{GitProbe, resolve_commit},
    probe_git_identity,
    utf8_path,
};
use crate::{
    provenance::{ProvenanceError, SourceIdentity, SourceInput, TreeDigest},
    sync::{CommandRunner, SyncDestination, Syncer},
};

/// A staged source and the identity recorded for it.
#[derive(Debug)]
pub struct StagedSource {
    /// Owns the private staging directory and removes it on drop.
    _directory: TempDir,
    /// Root of the staged copy.
    root: Utf8PathBuf,
    /// The facts recorded before and after staging.
    identity: SourceIdentity,
}

impl StagedSource {
    /// Returns the staged tree's root.
    #[must_use]
    pub fn root(&self) -> &Utf8Path { &self.root }

    /// Returns the identity recorded for this source.
    #[must_use]
    pub const fn identity(&self) -> &SourceIdentity { &self.identity }

    /// Consumes the staged source, returning the identity after the staging
    /// directory has been removed.
    #[must_use]
    pub fn into_identity(self) -> SourceIdentity { self.identity }
}

/// Stages a working tree by copying it through the configured syncer.
///
/// The copy uses the same `.gitignore` filter and `.git/` exclusion as an
/// ordinary remote sync, so the staged tree contains the files a run would have
/// sent. Git identity is read from the original source, before staging, because
/// `.git` is deliberately absent from the copy.
///
/// # Errors
///
/// Returns [`ProvenanceError::MissingSource`] when `source` is absent, and
/// propagates sync or digest failures.
///
/// # Examples
///
/// ```no_run
/// use camino::Utf8Path;
/// use mriya::{
///     provenance::stage_working_tree,
///     sync::{ProcessCommandRunner, SyncConfig, Syncer},
/// };
///
/// let syncer = Syncer::new(SyncConfig::load_without_cli_args()?, ProcessCommandRunner)?;
/// let staged = stage_working_tree(Utf8Path::new("."), &syncer)?;
/// assert!(staged.identity().tree_digest.starts_with("sha256:"));
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
pub fn stage_working_tree<R: CommandRunner>(
    source: &Utf8Path,
    syncer: &Syncer<R>,
) -> Result<StagedSource, ProvenanceError> {
    if !source.is_dir() {
        return Err(ProvenanceError::MissingSource {
            path: source.to_path_buf(),
        });
    }

    let before = probe_git_identity(syncer.runner(), source);
    let directory = staging_directory()?;
    let root = utf8_path(directory.path())?;
    syncer.sync(source, &SyncDestination::Local { path: root.clone() })?;
    let after = probe_git_identity(syncer.runner(), source);
    if before.identity != after.identity {
        return Err(ProvenanceError::SourceChanged {
            path: source.to_path_buf(),
        });
    }

    let digest = digest_tree(&root)?;
    Ok(assemble(
        StagedTree { directory, root },
        digest,
        before,
        SourceInput::WorkingTree {
            path: source.to_string(),
        },
    ))
}

/// Materializes a committed ref into a private staged tree.
///
/// The ref is resolved to a commit before anything is extracted, so two arms
/// that name the same commit produce the same digest even when one names it by
/// branch and the other by tag. Commits that declare submodules are refused:
/// `git archive` would not contain the submodule contents, so the digest could
/// not describe what a build would actually see.
///
/// # Errors
///
/// Returns [`ProvenanceError::RefRejected`] for an empty or option-like ref,
/// [`ProvenanceError::RefNotFound`] when the ref does not resolve,
/// [`ProvenanceError::Submodules`] for a commit with `.gitmodules`, and
/// propagates archive or digest failures.
pub fn stage_ref<R: CommandRunner>(
    repository: &Utf8Path,
    reference: &str,
    runner: &R,
) -> Result<StagedSource, ProvenanceError> {
    if !repository.is_dir() {
        return Err(ProvenanceError::MissingSource {
            path: repository.to_path_buf(),
        });
    }
    validate_reference(reference)?;

    let commit = resolve_commit(runner, repository, reference)?;
    reject_gitlinks(runner, repository, &commit)?;

    let directory = staging_directory()?;
    let root = utf8_path(directory.path())?;
    extract_archive(runner, repository, &commit, &root)?;

    let digest = digest_tree(&root)?;
    let probe = GitProbe {
        identity: None,
        unavailable_reason: Some(String::from(
            "source was materialized from a committed ref; dirty state does not apply",
        )),
    };
    Ok(assemble(
        StagedTree { directory, root },
        digest,
        probe,
        SourceInput::Ref {
            repository: repository.to_string(),
            reference: reference.to_owned(),
            commit,
        },
    ))
}

/// The directory and root of a staged tree.
struct StagedTree {
    /// Owns the private staging directory.
    directory: TempDir,
    /// Root of the staged copy.
    root: Utf8PathBuf,
}

/// Joins a staged directory, its digest and its Git facts into the public
/// record.
fn assemble(
    tree: StagedTree,
    digest: TreeDigest,
    probe: GitProbe,
    input: SourceInput,
) -> StagedSource {
    let commit = probe
        .identity
        .as_ref()
        .map(|identity| identity.commit.clone())
        .or_else(|| match &input {
            SourceInput::Ref { commit, .. } => Some(commit.clone()),
            SourceInput::WorkingTree { .. } => None,
        });
    let identity = SourceIdentity {
        input,
        commit,
        tree_digest: digest.digest,
        file_count: digest.file_count,
        total_bytes: digest.total_bytes,
        pinned_inputs: digest.pinned_inputs,
        git: probe.identity,
        git_unavailable_reason: probe.unavailable_reason,
    };
    StagedSource {
        _directory: tree.directory,
        root: tree.root,
        identity,
    }
}

/// Creates a private staging directory under the system temporary directory.
fn staging_directory() -> Result<TempDir, ProvenanceError> {
    Builder::new()
        .prefix("mriya-stage-")
        .tempdir()
        .map_err(|err| ProvenanceError::Staging {
            message: err.to_string(),
        })
}

/// Rejects refs that cannot be passed to Git safely.
fn validate_reference(reference: &str) -> Result<(), ProvenanceError> {
    let trimmed = reference.trim();
    if trimmed.is_empty() {
        return Err(ProvenanceError::RefRejected {
            reference: reference.to_owned(),
            reason: "a ref must not be empty",
        });
    }
    if trimmed.starts_with('-') {
        return Err(ProvenanceError::RefRejected {
            reference: reference.to_owned(),
            reason: "a ref must not begin with '-'",
        });
    }
    Ok(())
}

/// Refuses a commit that contains gitlinks.
///
/// A gitlink is the tree entry a submodule produces. `git archive` writes such
/// an entry as an empty directory without the submodule's contents, so the
/// staged digest could not describe what a build would see.
fn reject_gitlinks<R: CommandRunner>(
    runner: &R,
    repository: &Utf8Path,
    commit: &str,
) -> Result<(), ProvenanceError> {
    let args = vec![
        OsString::from("-C"),
        OsString::from(repository.as_str()),
        OsString::from("ls-tree"),
        OsString::from("-r"),
        OsString::from("--full-tree"),
        OsString::from(commit),
    ];
    let output = runner
        .run_captured("git", &args)
        .map_err(|err| ProvenanceError::Git {
            operation: "ls-tree",
            path: repository.to_path_buf(),
            message: err.to_string(),
        })?;
    if !output.is_success() {
        return Err(ProvenanceError::Git {
            operation: "ls-tree",
            path: repository.to_path_buf(),
            message: output.stderr.trim().to_owned(),
        });
    }
    if output
        .stdout
        .lines()
        .any(|line| line.starts_with("160000 "))
    {
        return Err(ProvenanceError::Submodules {
            repository: repository.to_path_buf(),
            commit: commit.to_owned(),
        });
    }
    Ok(())
}

/// Extracts `commit` into `root` using `git archive` and `tar -xf`.
///
/// The archive is written to a private temporary file rather than piped,
/// because the command runner captures text and a tar stream is not text.
fn extract_archive<R: CommandRunner>(
    runner: &R,
    repository: &Utf8Path,
    commit: &str,
    root: &Utf8Path,
) -> Result<(), ProvenanceError> {
    let archive = Builder::new()
        .prefix("mriya-archive-")
        .suffix(".tar")
        .tempfile()
        .map_err(|err| ProvenanceError::Archive {
            repository: repository.to_path_buf(),
            commit: commit.to_owned(),
            message: format!("could not create the archive file: {err}"),
        })?;
    let archive_path = utf8_path(archive.path())?;

    let archive_args = vec![
        OsString::from("-C"),
        OsString::from(repository.as_str()),
        OsString::from("archive"),
        OsString::from("--format=tar"),
        OsString::from(format!("--output={archive_path}")),
        OsString::from(commit),
    ];
    run_archive_tool(
        runner,
        ArchiveStep {
            program: "git",
            args: &archive_args,
            repository,
            commit,
            operation: "git archive",
        },
    )?;

    let extract_args = vec![
        OsString::from("-xf"),
        OsString::from(archive_path.as_str()),
        OsString::from("-C"),
        OsString::from(root.as_str()),
    ];
    run_archive_tool(
        runner,
        ArchiveStep {
            program: "tar",
            args: &extract_args,
            repository,
            commit,
            operation: "tar -xf",
        },
    )
}

/// One archive tool invocation.
#[derive(Clone, Copy)]
struct ArchiveStep<'a> {
    /// Program to run.
    program: &'a str,
    /// Its arguments.
    args: &'a [OsString],
    /// Repository the archive belongs to.
    repository: &'a Utf8Path,
    /// Commit being materialized.
    commit: &'a str,
    /// Operation label used in the error.
    operation: &'a str,
}

/// Runs one archive step and reports a non-zero status as an archive failure.
fn run_archive_tool<R: CommandRunner>(
    runner: &R,
    step: ArchiveStep<'_>,
) -> Result<(), ProvenanceError> {
    let output = runner
        .run(step.program, step.args)
        .map_err(|err| ProvenanceError::Archive {
            repository: step.repository.to_path_buf(),
            commit: step.commit.to_owned(),
            message: format!("{} could not start: {err}", step.operation),
        })?;
    if output.is_success() {
        return Ok(());
    }
    Err(ProvenanceError::Archive {
        repository: step.repository.to_path_buf(),
        commit: step.commit.to_owned(),
        message: format!("{} failed: {}", step.operation, output.stderr.trim()),
    })
}
