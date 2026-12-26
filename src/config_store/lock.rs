//! Cross-process guard shared by volume configuration and owned-volume
//! deletion.
//!
//! `mriya init` can record the cache volume in `mriya.toml` while `mriya
//! recover` is deleting the volumes an interrupted run owned. Both paths take
//! an exclusive advisory lock on a file beside the selected configuration
//! file, so the deletion check and the configuration write cannot interleave:
//! either the write completes before the deletion reads the effective ID, or
//! the deletion finishes before the write begins.
//!
//! The lock is an OS advisory lock on a stable lock file. The file is
//! deliberately not removed when the guard drops, because unlinking a locked
//! file would let a third process create a different inode and acquire a
//! second lock alongside the first.
//!
//! The guard keeps the `cap_std` handle, so the capability policy still
//! governs which directory the lock lives in. Unix takes `flock(2)` through
//! `rustix` on that handle. Windows converts a clone of it to a standard
//! handle and takes the standard library's exclusive lock, which is
//! `LockFileEx` on that target; there is no no-op fallback, because a silently
//! unguarded configuration write could race a deletion there too. The Windows
//! conversion is compiled only on Windows, so the standard handle and its
//! lock never appear on the path this host builds.

use camino::Utf8Path;
#[cfg(unix)]
use cap_std::fs_utf8::OpenOptionsExt as _;
use cap_std::{
    ambient_authority,
    fs_utf8::{Dir, File, OpenOptions},
};

use super::{ConfigStore, ConfigStoreError, split_config_path};

/// Holds the advisory lock that serializes volume configuration changes with
/// owned-volume deletion.
#[derive(Debug)]
pub struct VolumeConfigLock {
    /// Open lock-file handle. The advisory lock is released when it drops.
    ///
    /// The handle stays a capability handle: escaping it to `std::fs::File` to
    /// call the platform lock would bypass the capability-based filesystem
    /// policy. The Windows path clones it inside a `#[cfg(windows)]` function.
    _file: File,
    /// The standard handle that actually holds the Windows lock.
    ///
    /// Closing this handle releases the `LockFileEx` lock, so it must live as
    /// long as the guard; dropping the temporary clone at the end of
    /// acquisition would release the lock immediately.
    #[cfg(windows)]
    _locked: std::fs::File,
}

impl ConfigStore {
    /// Locks the selected configuration file against concurrent volume
    /// changes.
    ///
    /// The guard and [`super::ConfigWriter::write_volume_id`] share one lock
    /// file, so a writer and a cleanup process cannot act on the same volume
    /// between the other's check and its change.
    ///
    /// # Returns
    ///
    /// A guard that blocks other lockers until it is dropped.
    ///
    /// # Errors
    ///
    /// Returns [`ConfigStoreError::NoCandidates`] when discovery has no path,
    /// [`ConfigStoreError::Selection`] when the configured selector cannot be
    /// loaded, [`ConfigStoreError::NonUtf8Path`] for a non-UTF-8 target, or
    /// [`ConfigStoreError::Io`] when the lock file cannot be opened or locked.
    pub fn lock_volume_config(&self) -> Result<VolumeConfigLock, ConfigStoreError> {
        let target = self.resolve_target()?;
        VolumeConfigLock::acquire(&target.path)
    }
}

impl VolumeConfigLock {
    /// Acquires the advisory lock for `config`.
    pub(super) fn acquire(config: &Utf8Path) -> Result<Self, ConfigStoreError> {
        let (parent, file_name) = split_config_path(config)?;
        Dir::create_ambient_dir_all(parent, ambient_authority()).map_err(|error| {
            ConfigStoreError::Io {
                path: parent.to_path_buf(),
                message: error.to_string(),
            }
        })?;
        let dir = Dir::open_ambient_dir(parent, ambient_authority()).map_err(|error| {
            ConfigStoreError::Io {
                path: parent.to_path_buf(),
                message: error.to_string(),
            }
        })?;
        let lock_name = format!(".{file_name}.lock");
        let lock_path = parent.join(&lock_name);
        let mut options = OpenOptions::new();
        options.read(true).write(true).create(true);
        #[cfg(unix)]
        options.mode(0o600);
        let file = dir
            .open_with(&lock_name, &options)
            .map_err(|error| ConfigStoreError::Io {
                path: lock_path.clone(),
                message: error.to_string(),
            })?;
        #[cfg(unix)]
        {
            lock_exclusively(&file, &lock_path)?;
            Ok(Self { _file: file })
        }
        #[cfg(windows)]
        {
            let locked = lock_exclusively(&file, &lock_path)?;
            Ok(Self {
                _file: file,
                _locked: locked,
            })
        }
    }
}

/// Takes the exclusive platform lock on `file`.
///
/// Unix uses `flock(2)` directly on the capability handle, so the original
/// handle is what holds the lock.
#[cfg(unix)]
fn lock_exclusively(file: &File, path: &Utf8Path) -> Result<(), ConfigStoreError> {
    rustix::fs::flock(file, rustix::fs::FlockOperation::LockExclusive).map_err(|error| {
        ConfigStoreError::Io {
            path: path.to_path_buf(),
            message: error.to_string(),
        }
    })
}

/// Takes the exclusive platform lock on `file` for Windows and returns the
/// handle that holds it.
///
/// The standard library's exclusive lock is `LockFileEx` on Windows. A clone
/// is converted to a standard handle and the guard keeps it: closing the
/// handle releases the lock, so returning only `()` would drop the guard's
/// hold immediately. The capability handle is kept alongside it so the
/// original open handle also remains governed by the directory capability.
#[cfg(windows)]
fn lock_exclusively(file: &File, path: &Utf8Path) -> Result<std::fs::File, ConfigStoreError> {
    let owned = file
        .try_clone()
        .map(|clone| clone.into_std())
        .map_err(|error| ConfigStoreError::Io {
            path: path.to_path_buf(),
            message: error.to_string(),
        })?;
    owned.lock().map_err(|error| ConfigStoreError::Io {
        path: path.to_path_buf(),
        message: error.to_string(),
    })?;
    Ok(owned)
}
