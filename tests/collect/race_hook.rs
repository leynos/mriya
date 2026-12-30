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
