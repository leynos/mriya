//! Scripted filesystem replacement hooks for boundary-race tests.
//!
//! A hook records one directory that is replaced by a symbolic link after a
//! collection command finishes. The replacement happens at the next point in
//! the command sequence, mimicking a guest process that changes the workspace
//! between validation and access.

use std::{
    io,
    sync::{Arc, Mutex, PoisonError},
};

use camino::Utf8PathBuf;
use cap_std::fs_utf8::Dir;

/// One replacement to perform: `relative` becomes a symlink to `target`.
#[derive(Clone)]
struct Swap {
    /// Guest-relative path to remove and replace.
    relative: String,
    /// Symlink target, normally a directory outside the workspace.
    target: String,
}

/// The configured race hooks for one `FsRunner`.
#[derive(Clone, Default)]
pub(super) struct RaceHooks {
    /// Replacement applied after the early boundary check succeeds.
    after_precheck: Arc<Mutex<Option<Swap>>>,
    /// Replacement applied after the digest walk succeeds.
    after_digest: Arc<Mutex<Option<Swap>>>,
    /// Workspace root replacement applied after the early boundary check.
    root_after_precheck: Arc<Mutex<Option<(String, String)>>>,
    /// Workspace root replacement applied after the digest walk succeeds.
    root_after_digest: Arc<Mutex<Option<(String, String)>>>,
    /// Root directory swap applied after the early boundary check.
    root_directory_after_precheck: Arc<Mutex<Option<(String, Utf8PathBuf, String)>>>,
    /// Root directory swap applied after the digest walk succeeds.
    root_directory_after_digest: Arc<Mutex<Option<(String, Utf8PathBuf, String)>>>,
    /// Declared leaf replacement during the digest walk.
    during_digest: Arc<Mutex<Option<Swap>>>,
}

impl RaceHooks {
    /// Configures a replacement after the early boundary check passes.
    ///
    /// # Parameters
    /// - `relative`: guest-relative directory or file to replace.
    /// - `target`: symlink target to point at after removal.
    pub(super) fn replace_after_precheck(&self, relative: &str, target: &str) {
        *self
            .after_precheck
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = Some(Swap {
            relative: relative.to_owned(),
            target: target.to_owned(),
        });
    }

    /// Configures a replacement after the digest walk succeeds.
    ///
    /// # Parameters
    /// - `relative`: guest-relative directory or file to replace.
    /// - `target`: symlink target to point at after removal.
    pub(super) fn replace_after_digest(&self, relative: &str, target: &str) {
        *self
            .after_digest
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = Some(Swap {
            relative: relative.to_owned(),
            target: target.to_owned(),
        });
    }

    /// Configures the workspace root `relative` to become a symlink to `target`
    /// after the early boundary check succeeds.
    pub(super) fn replace_root_after_precheck(&self, relative: &str, target: &str) {
        *self
            .root_after_precheck
            .lock()
            .unwrap_or_else(PoisonError::into_inner) =
            Some((relative.to_owned(), target.to_owned()));
    }

    /// Configures the workspace root `relative` to become a symlink to `target`
    /// after the digest walk succeeds.
    pub(super) fn replace_root_after_digest(&self, relative: &str, target: &str) {
        *self
            .root_after_digest
            .lock()
            .unwrap_or_else(PoisonError::into_inner) =
            Some((relative.to_owned(), target.to_owned()));
    }

    /// Replaces the workspace root with a symlink after the precheck,
    /// consuming the hook once.
    ///
    /// # Errors
    ///
    /// Returns the I/O error when the parent directory cannot be opened or the
    /// workspace cannot be replaced.
    pub(super) fn apply_root_after_precheck(&self, guest: &Dir) -> io::Result<()> {
        apply_root(&self.root_after_precheck, guest)
    }

    /// Replaces the workspace root with a symlink after the digest walk,
    /// consuming the hook once.
    ///
    /// # Errors
    ///
    /// Returns the I/O error when the parent directory cannot be opened or the
    /// workspace cannot be replaced.
    pub(super) fn apply_root_after_digest(&self, guest: &Dir) -> io::Result<()> {
        apply_root(&self.root_after_digest, guest)
    }

    /// Configures the workspace root `relative` to become another directory
    /// holding `source` after the early boundary check succeeds.
    pub(super) fn replace_root_with_directory_after_precheck(
        &self,
        relative: &str,
        source: &Utf8PathBuf,
        replacement_name: &str,
    ) {
        *self
            .root_directory_after_precheck
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = Some((
            relative.to_owned(),
            source.clone(),
            replacement_name.to_owned(),
        ));
    }

    /// Configures the workspace root `relative` to become another directory
    /// holding `source` after the digest walk succeeds.
    pub(super) fn replace_root_with_directory_after_digest(
        &self,
        relative: &str,
        source: &Utf8PathBuf,
        replacement_name: &str,
    ) {
        *self
            .root_directory_after_digest
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = Some((
            relative.to_owned(),
            source.clone(),
            replacement_name.to_owned(),
        ));
    }

    /// Configures `relative` to be replaced by a symlink to `target` while the
    /// digest command runs.
    pub(super) fn replace_during_digest(&self, relative: &str, target: &str) {
        *self
            .during_digest
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = Some(Swap {
            relative: relative.to_owned(),
            target: target.to_owned(),
        });
    }

    /// Returns the guest-relative path configured to be replaced during the
    /// digest, if any.
    pub(super) fn during_digest_target(&self) -> Option<String> {
        self.during_digest
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .as_ref()
            .map(|swap| swap.relative.clone())
    }

    /// Returns the symlink target configured for a replacement during the
    /// digest, if any.
    pub(super) fn during_digest_symlink_target(&self) -> Option<String> {
        self.during_digest
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .as_ref()
            .map(|swap| swap.target.clone())
    }

    /// Applies and consumes a directory replacement of the workspace root
    /// after the early boundary check.
    ///
    /// # Errors
    ///
    /// Returns the I/O error when the replacement cannot be prepared or renamed
    /// into place.
    pub(super) fn apply_root_directory_after_precheck(&self, guest: &Dir) -> io::Result<()> {
        apply_root_directory(&self.root_directory_after_precheck, guest)
    }

    /// Applies and consumes a directory replacement of the workspace root
    /// after the digest walk.
    ///
    /// # Errors
    ///
    /// Returns the I/O error when the replacement cannot be prepared or renamed
    /// into place.
    pub(super) fn apply_root_directory_after_digest(&self, guest: &Dir) -> io::Result<()> {
        apply_root_directory(&self.root_directory_after_digest, guest)
    }

    /// Applies and consumes the post-precheck replacement, if configured.
    ///
    /// # Errors
    ///
    /// Returns the I/O error when the guest path cannot be replaced.
    pub(super) fn apply_after_precheck(&self, guest: &Dir) -> io::Result<()> {
        apply(&self.after_precheck, guest)
    }

    /// Applies and consumes the post-digest replacement, if configured.
    ///
    /// # Errors
    ///
    /// Returns the I/O error when the guest path cannot be replaced.
    pub(super) fn apply_after_digest(&self, guest: &Dir) -> io::Result<()> {
        apply(&self.after_digest, guest)
    }
}

/// Replaces the configured path with a symlink, consuming the hook once.
fn apply(slot: &Mutex<Option<Swap>>, guest: &Dir) -> io::Result<()> {
    let Some(swap) = slot.lock().unwrap_or_else(PoisonError::into_inner).take() else {
        return Ok(());
    };
    let metadata = guest.symlink_metadata(&swap.relative)?;
    if metadata.is_dir() {
        guest.remove_dir_all(&swap.relative)?;
    } else {
        guest.remove_file(&swap.relative)?;
    }
    guest.symlink_contents(&swap.target, &swap.relative)
}

/// Replaces the configured workspace root with a symlink, consuming the hook
/// once.
fn apply_root(slot: &Mutex<Option<(String, String)>>, guest: &Dir) -> io::Result<()> {
    let Some((relative, target)) = slot.lock().unwrap_or_else(PoisonError::into_inner).take()
    else {
        return Ok(());
    };
    let metadata = guest.symlink_metadata(&relative)?;
    if metadata.is_dir() {
        guest.remove_dir_all(&relative)?;
    } else {
        guest.remove_file(&relative)?;
    }
    guest.symlink_contents(&target, &relative)
}

/// Replaces the workspace root with another directory, consuming the hook once.
///
/// The replacement directory is assembled under a non-reserved name beside the
/// root and renamed over it, which changes the root's device and inode identity
/// while leaving a real directory at the configured path.
fn apply_root_directory(
    slot: &Mutex<Option<(String, Utf8PathBuf, String)>>,
    guest: &Dir,
) -> io::Result<()> {
    let Some((relative, source, replacement_name)) =
        slot.lock().unwrap_or_else(PoisonError::into_inner).take()
    else {
        return Ok(());
    };
    let metadata = guest.symlink_metadata(&relative)?;
    if metadata.is_dir() {
        guest.remove_dir_all(&relative)?;
    } else {
        guest.remove_file(&relative)?;
    }
    let source_dir = Dir::open_ambient_dir(&source, cap_std::ambient_authority())?;
    guest.create_dir(&replacement_name)?;
    let replacement = guest.open_dir(&replacement_name)?;
    copy_directory_tree(&source_dir, &replacement)?;
    guest.rename(&replacement_name, guest, &relative)?;
    Ok(())
}

/// Copies one directory tree into an existing capability directory.
fn copy_directory_tree(source: &Dir, destination: &Dir) -> io::Result<()> {
    let read_from = |entry: &cap_std::fs_utf8::DirEntry| -> io::Result<Vec<u8>> {
        use std::io::Read as _;
        let mut file = entry.open()?;
        let mut bytes = Vec::new();
        file.read_to_end(&mut bytes)?;
        Ok(bytes)
    };
    for entry_result in source.entries()? {
        let entry = entry_result?;
        let Some(name) = entry.file_name().ok() else {
            continue;
        };
        let file_type = entry.file_type()?;
        if file_type.is_dir() {
            destination.create_dir(&name)?;
            let child = destination.open_dir(&name)?;
            let source_child = entry.open_dir()?;
            copy_directory_tree(&source_child, &child)?;
        } else if file_type.is_file() {
            let bytes = read_from(&entry)?;
            destination.write(&name, &bytes)?;
        }
    }
    Ok(())
}
