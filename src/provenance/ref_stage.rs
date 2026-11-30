//! Materializing a committed ref into a private staged tree.
//!
//! A ref is resolved to a commit before anything is extracted, so two arms that
//! name the same commit produce the same digest even when one names it by
//! branch and the other by tag. The extraction refuses gitlinks and verifies
//! that every committed path survived `git archive`'s attribute processing.

use std::ffi::OsString;

use camino::{Utf8Path, Utf8PathBuf};
use tempfile::Builder;

use super::{
    GitProbe,
    ProvenanceError,
    SourceInput,
    StagedSource,
    digest_tree,
    git::{REPOSITORY_ENV, resolve_commit},
    staging::{StagedTree, assemble, staging_directory},
    utf8_path,
};
use crate::sync::CommandRunner;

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

    let repository_root = repository_root(runner, repository)?;
    let commit = resolve_commit(runner, &repository_root, reference)?;
    let committed_paths = reject_gitlinks(runner, &repository_root, &commit)?;

    let directory = staging_directory()?;
    let root = utf8_path(directory.path())?;
    extract_archive(runner, &repository_root, &commit, &root)?;

    let digest = digest_tree(&root)?;
    verify_committed_paths(&digest.entries, &committed_paths, &repository_root, &commit)?;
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

/// Resolves the repository root containing `repository`.
///
/// `git ls-tree --full-tree` reports root-relative paths while `git archive`
/// archives the directory it runs in. Resolving the root first makes both
/// commands use the same scope.
fn repository_root<R: CommandRunner>(
    runner: &R,
    repository: &Utf8Path,
) -> Result<Utf8PathBuf, ProvenanceError> {
    let args = vec![
        OsString::from("-C"),
        OsString::from(repository.as_str()),
        OsString::from("rev-parse"),
        OsString::from("--show-toplevel"),
    ];
    let output = runner
        .run_captured_with_env("git", &args, REPOSITORY_ENV)
        .map_err(|err| ProvenanceError::Git {
            operation: "rev-parse",
            path: repository.to_path_buf(),
            message: err.to_string(),
        })?;
    if !output.is_success() {
        return Err(ProvenanceError::Git {
            operation: "rev-parse",
            path: repository.to_path_buf(),
            message: output.stderr.trim().to_owned(),
        });
    }
    let root = output.stdout.trim();
    if root.is_empty() {
        return Err(ProvenanceError::Git {
            operation: "rev-parse",
            path: repository.to_path_buf(),
            message: String::from("git rev-parse --show-toplevel returned nothing"),
        });
    }
    Ok(Utf8PathBuf::from(root))
}

/// Refuses a commit that contains gitlinks and returns its committed paths.
///
/// A gitlink is the tree entry a submodule produces. `git archive` writes such
/// an entry as an empty directory without the submodule's contents, so the
/// staged digest could not describe what a build would see.
fn reject_gitlinks<R: CommandRunner>(
    runner: &R,
    repository: &Utf8Path,
    commit: &str,
) -> Result<Vec<String>, ProvenanceError> {
    let args = vec![
        OsString::from("-C"),
        OsString::from(repository.as_str()),
        OsString::from("ls-tree"),
        OsString::from("-r"),
        OsString::from("-z"),
        OsString::from("--full-tree"),
        OsString::from(commit),
    ];
    let output = runner
        .run_captured_with_env("git", &args, REPOSITORY_ENV)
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

    let mut paths = Vec::new();
    for record in output
        .stdout
        .split('\0')
        .filter(|record| !record.is_empty())
    {
        if record.starts_with("160000 ") {
            return Err(ProvenanceError::Submodules {
                repository: repository.to_path_buf(),
                commit: commit.to_owned(),
            });
        }
        if let Some((_, path)) = record.split_once('\t') {
            paths.push(path.to_owned());
        }
    }
    Ok(paths)
}

/// Verifies that every committed path survived extraction.
///
/// `git archive` applies `export-ignore` attributes, so a committed file can
/// be absent even though the archive command succeeded. The digest must
/// describe the commit, so an omission is refused rather than recorded.
fn verify_committed_paths(
    entries: &[super::TreeEntry],
    committed_paths: &[String],
    repository: &Utf8Path,
    commit: &str,
) -> Result<(), ProvenanceError> {
    let present: std::collections::BTreeSet<&str> = entries
        .iter()
        .filter(|entry| entry.kind != super::EntryKind::Directory)
        .map(|entry| entry.path.as_str())
        .collect();
    let missing = committed_paths
        .iter()
        .filter(|path| !present.contains(path.as_str()))
        .cloned()
        .collect::<Vec<_>>();
    if missing.is_empty() {
        return Ok(());
    }
    Err(ProvenanceError::Archive {
        repository: repository.to_path_buf(),
        commit: commit.to_owned(),
        message: format!(
            "committed paths were omitted during extraction (export-ignore?): {}",
            missing.join(", ")
        ),
    })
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
            removed_env: REPOSITORY_ENV,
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
            removed_env: &[],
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
    /// Environment variables removed from the child.
    removed_env: &'a [&'a str],
}

/// Runs one archive step and reports a non-zero status as an archive failure.
fn run_archive_tool<R: CommandRunner>(
    runner: &R,
    step: ArchiveStep<'_>,
) -> Result<(), ProvenanceError> {
    let output = runner
        .run_captured_with_env(step.program, step.args, step.removed_env)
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
