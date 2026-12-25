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
    ToolError,
    ToolRunner,
    digest_tree,
    git::{REPOSITORY_ENV, resolve_commit},
    ref_tree::{Verification, read_committed_tree, verify_committed_contents},
    staging::{StagedTree, assemble, create_staged_root, staging_directory},
    utf8_path,
};

/// Materializes a committed ref into a private staged tree.
///
/// The ref is resolved to a commit before anything is extracted, so two arms
/// that name the same commit produce the same digest even when one names it by
/// branch and the other by tag. Commits that declare submodules are refused:
/// `git archive` would not contain the submodule contents, so the digest could
/// not describe what a build would actually see. Extracted content is verified
/// against the committed blobs, because `git archive` applies `export-subst`,
/// `ident` and end-of-line attributes.
///
/// # Errors
///
/// Returns [`ProvenanceError::RefRejected`] for an empty or option-like ref,
/// [`ProvenanceError::RefNotFound`] when the ref does not resolve,
/// [`ProvenanceError::Submodules`] for a commit with `.gitmodules` or a
/// gitlink, [`ProvenanceError::Archive`] when an attribute omits or alters a
/// committed path, and propagates other archive or digest failures.
pub fn stage_ref<R: ToolRunner>(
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
    let committed_blobs = read_committed_tree(runner, &repository_root, &commit)?;

    let directory = staging_directory()?;
    let root = create_staged_root(&directory)?;
    extract_archive(runner, &repository_root, &commit, &root)?;

    let digest = digest_tree(&root)?;
    verify_committed_contents(Verification {
        entries: &digest.entries,
        blobs: &committed_blobs,
        root: &root,
        repository: &repository_root,
        commit: &commit,
    })?;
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
fn repository_root<R: ToolRunner>(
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
    let root = strip_git_line_ending(&output.stdout);
    if root.is_empty() {
        return Err(ProvenanceError::Git {
            operation: "rev-parse",
            path: repository.to_path_buf(),
            message: String::from("git rev-parse --show-toplevel returned nothing"),
        });
    }
    Ok(Utf8PathBuf::from(root))
}

/// Removes the one line terminator Git appends to a single-line answer.
///
/// Only the terminator is removed: a repository path can contain leading or
/// trailing spaces, and trimming the whole answer would address a different
/// directory.
fn strip_git_line_ending(text: &str) -> &str {
    let without_newline = text.strip_suffix('\n').unwrap_or(text);
    without_newline
        .strip_suffix('\r')
        .unwrap_or(without_newline)
}

/// Extracts `commit` into `root` using `git archive` and `tar -xf`.
///
/// The archive is written to a private temporary file rather than piped,
/// because the command runner captures text and a tar stream is not text.
fn extract_archive<R: ToolRunner>(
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
fn run_archive_tool<R: ToolRunner>(
    runner: &R,
    step: ArchiveStep<'_>,
) -> Result<(), ProvenanceError> {
    let output = runner
        .run_captured_with_env(step.program, step.args, step.removed_env)
        .map_err(|err| match err {
            // A step stopped at the declared lifetime is an expiry, so the
            // typed error must survive for the recorded outcome.
            ToolError::DeadlineExceeded { program, stop_note } => {
                ProvenanceError::StagingExpired { program, stop_note }
            }
            other @ ToolError::Other(_) => ProvenanceError::Archive {
                repository: step.repository.to_path_buf(),
                commit: step.commit.to_owned(),
                message: format!("{} could not start: {other}", step.operation),
            },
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
