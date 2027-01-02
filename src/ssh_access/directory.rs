//! Creation of the ephemeral key's private directory outside the workspace.
//!
//! `tempfile` creates under the system temporary directory, which honours
//! `TMPDIR` on Unix. An operator can point `TMPDIR` at a directory inside the
//! workspace being synchronized, directly or through a symbolic link, and
//! rsync would then copy the private key to the instance. The directory is
//! therefore created under a candidate base only after resolving both the
//! workspace and the created directory, and a candidate that resolves inside
//! the workspace is discarded in favour of the next base.

use camino::{Utf8Path, Utf8PathBuf};
use tempfile::TempDir;

use super::{SshAccessError, restrict::restrict_directory};

/// Prefix of the private directory's name.
const KEY_DIRECTORY_PREFIX: &str = "mriya-ssh-key-";

/// Creates a private directory that resolves outside `workspace`.
///
/// The system temporary directory is tried first, followed on Unix by `/tmp`
/// and `/var/tmp` when they differ, so a workspace-local `TMPDIR` falls back
/// to a location the synchronization cannot reach. Each candidate is resolved
/// through symbolic links before it is accepted.
///
/// # Errors
///
/// Returns [`SshAccessError::TempDirectory`] when the workspace cannot be
/// resolved, when no candidate base produces a directory outside it, or when
/// the selected directory's permissions cannot be restricted.
pub(super) fn create_private_directory(workspace: &Utf8Path) -> Result<TempDir, SshAccessError> {
    create_private_directory_with_bases(workspace, temp_base_candidates())
}

/// Candidate temporary roots, in preference order.
fn temp_base_candidates() -> Vec<Utf8PathBuf> {
    let mut bases = Vec::new();
    if let Ok(temp_dir) = Utf8PathBuf::from_path_buf(std::env::temp_dir()) {
        bases.push(temp_dir);
    }
    #[cfg(unix)]
    for fallback in ["/tmp", "/var/tmp"] {
        let candidate = Utf8PathBuf::from(fallback);
        if !bases.iter().any(|base| base == &candidate) {
            bases.push(candidate);
        }
    }
    bases
}

/// Creates a private directory using `bases` in order, skipping a base whose
/// directory resolves inside `workspace`.
fn create_private_directory_with_bases(
    workspace: &Utf8Path,
    bases: Vec<Utf8PathBuf>,
) -> Result<TempDir, SshAccessError> {
    let canonical_workspace =
        workspace
            .canonicalize_utf8()
            .map_err(|err| SshAccessError::TempDirectory {
                message: format!("cannot resolve the synchronized workspace `{workspace}`: {err}"),
            })?;
    let mut reasons = Vec::new();
    for base in bases {
        match try_create_outside(&base, &canonical_workspace) {
            Ok(Some(directory)) => {
                restrict_directory(&directory)?;
                return Ok(directory);
            }
            Ok(None) => reasons.push(format!(
                "`{base}` resolves inside the synchronized workspace"
            )),
            Err(message) => reasons.push(message),
        }
    }
    Err(SshAccessError::TempDirectory {
        message: format!(
            "could not create a private directory outside the synchronized workspace: {}",
            reasons.join("; ")
        ),
    })
}

/// Tries one temporary base, returning the new directory only when it resolves
/// outside `workspace`.
fn try_create_outside(
    base: &Utf8Path,
    canonical_workspace: &Utf8Path,
) -> Result<Option<TempDir>, String> {
    let mut builder = tempfile::Builder::new();
    builder.prefix(KEY_DIRECTORY_PREFIX);
    let directory = builder
        .tempdir_in(base.as_std_path())
        .map_err(|err| format!("`{base}` could not be used: {err}"))?;
    let created = Utf8Path::from_path(directory.path())
        .ok_or_else(|| format!("the directory created under `{base}` is not UTF-8"))?;
    let canonical = created
        .canonicalize_utf8()
        .map_err(|err| format!("`{base}` could not be resolved: {err}"))?;
    if canonical.starts_with(canonical_workspace) {
        return Ok(None);
    }
    Ok(Some(directory))
}

#[cfg(test)]
mod tests {
    //! Unit tests for choosing a private directory outside the workspace.

    use cap_std::{ambient_authority, fs_utf8::Dir};
    use tempfile::TempDir;

    use super::*;

    /// Creates `relative` as a directory tree under `root`.
    fn create_dir(root: &Utf8Path, relative: &str) {
        let dir = Dir::open_ambient_dir(root, ambient_authority()).expect("root opens");
        dir.create_dir_all(relative).expect("directory creates");
    }

    /// Returns a resolved temporary test path.
    fn utf8(path: &Utf8Path) -> &Utf8Path { path }

    /// Creates a root with an empty workspace and an outside directory.
    fn fixture() -> (TempDir, Utf8PathBuf, Utf8PathBuf) {
        let root = TempDir::new().expect("temp root");
        let root_path = Utf8PathBuf::from_path_buf(root.path().to_path_buf())
            .expect("temporary test path is UTF-8");
        let workspace = root_path.join("workspace");
        let outside = root_path.join("outside");
        create_dir(utf8(&root_path), "workspace");
        create_dir(utf8(&root_path), "outside");
        (root, workspace, outside)
    }

    /// A key directory created under a base outside the workspace is returned
    /// and resolves outside the workspace.
    #[test]
    fn a_key_directory_is_created_outside_the_workspace() {
        let (_root, workspace, outside) = fixture();

        let directory = create_private_directory_with_bases(&workspace, vec![outside.clone()])
            .expect("an outside base must succeed");
        let canonical_workspace = workspace.canonicalize_utf8().expect("workspace resolves");
        let canonical_directory = Utf8Path::from_path(directory.path())
            .expect("created path is UTF-8")
            .canonicalize_utf8()
            .expect("key dir resolves");

        assert!(
            !canonical_directory.starts_with(&canonical_workspace),
            "key directory {canonical_directory} must not be inside workspace {canonical_workspace}"
        );
        assert!(
            canonical_directory.starts_with(outside.canonicalize_utf8().expect("outside resolves")),
            "key directory {canonical_directory} must use the outside base"
        );
    }

    /// A workspace-local `TMPDIR` candidate is skipped for an outside base.
    #[test]
    fn a_workspace_local_tmpdir_falls_back_to_an_outside_directory() {
        let (_root, workspace, outside) = fixture();
        let workspace_tmp = workspace.join("tmp");
        create_dir(&workspace, "tmp");

        let directory =
            create_private_directory_with_bases(&workspace, vec![workspace_tmp, outside])
                .expect("the outside fallback must succeed");
        let canonical_workspace = workspace.canonicalize_utf8().expect("workspace resolves");
        let canonical_directory = Utf8Path::from_path(directory.path())
            .expect("created path is UTF-8")
            .canonicalize_utf8()
            .expect("key dir resolves");

        assert!(
            !canonical_directory.starts_with(&canonical_workspace),
            "a workspace-local TMPDIR must not receive the key: {canonical_directory}"
        );
    }

    /// A symbolic link whose target is inside the workspace is also skipped.
    #[cfg(unix)]
    #[test]
    fn a_symlinked_workspace_tmpdir_falls_back_to_an_outside_directory() {
        let (root, workspace, outside) = fixture();
        let root_path = Utf8PathBuf::from_path_buf(root.path().to_path_buf())
            .expect("temporary test path is UTF-8");
        create_dir(&workspace, "tmp");
        let root_dir = Dir::open_ambient_dir(&root_path, ambient_authority()).expect("root opens");
        root_dir
            .symlink_contents("workspace/tmp", "tmp-alias")
            .expect("alias symlink");
        let alias = root_path.join("tmp-alias");

        let directory = create_private_directory_with_bases(&workspace, vec![alias, outside])
            .expect("the outside fallback must succeed");
        let canonical_workspace = workspace.canonicalize_utf8().expect("workspace resolves");
        let canonical_directory = Utf8Path::from_path(directory.path())
            .expect("created path is UTF-8")
            .canonicalize_utf8()
            .expect("key dir resolves");

        assert!(
            !canonical_directory.starts_with(&canonical_workspace),
            "a symlinked workspace TMPDIR must not receive the key: {canonical_directory}"
        );
    }

    /// When every candidate resolves inside the workspace, creation fails with
    /// an actionable message instead of placing the key in the workspace.
    #[test]
    fn a_workspace_containing_every_temp_base_is_refused() {
        let (_root, workspace, _outside) = fixture();
        let local = workspace.join("tmp");
        create_dir(&workspace, "tmp");

        let error = create_private_directory_with_bases(&workspace, vec![local])
            .expect_err("no outside base must refuse the key");
        let message = error.to_string();

        assert!(
            message.contains("outside the synchronized workspace"),
            "{message}"
        );
        assert!(
            message.contains("resolves inside the synchronized workspace"),
            "{message}"
        );
    }
}
