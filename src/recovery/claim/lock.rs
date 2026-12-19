//! The OS locks that serialize claiming across processes.
//!
//! A claim is taken under a per-directory serialization lock, and a holder
//! keeps an exclusive lock on its own claim file for the whole replay. The
//! kernel releases both when the process dies, so a crashed recovery never
//! blocks its journal for ever.

use std::time::{Duration, SystemTime};

use camino::Utf8Path;
#[cfg(unix)]
use cap_std::fs_utf8::OpenOptionsExt as _;
use cap_std::fs_utf8::{Dir, File, OpenOptions};

use super::super::JournalError;

/// Stable file whose advisory lock serializes claim creation and takeover.
///
/// The file is never removed: unlinking a locked file would let another
/// process create a different inode and serialize against nobody.
const CLAIM_SERIALIZATION_FILE: &str = ".claims.lock";

/// What attempting the claim file's exclusive lock established.
#[derive(Clone, Copy, Eq, PartialEq)]
pub(super) enum ClaimLock {
    /// The lock was taken, so no live claimant holds it.
    Free,
    /// Another handle, in this or another process, still holds the lock.
    Held,
    /// The lock could not be attempted; nothing is proven.
    Unavailable,
}

/// Attempts the claim file's exclusive lock without blocking.
pub(super) fn claim_lock_state(dir: &Dir, name: &str) -> ClaimLock {
    let Ok(file) = dir.open(name) else {
        return ClaimLock::Unavailable;
    };
    probe_exclusive_lock(&file)
}

/// Attempts a non-blocking exclusive lock on an open handle.
///
/// Unix takes the lock on the capability handle itself, so it stays inside the
/// filesystem policy, and the non-blocking form distinguishes a held lock from
/// an unavailable one.
#[cfg(unix)]
fn probe_exclusive_lock(file: &File) -> ClaimLock {
    match rustix::fs::flock(file, rustix::fs::FlockOperation::NonBlockingLockExclusive) {
        Ok(()) => ClaimLock::Free,
        Err(error) if error == rustix::io::Errno::WOULDBLOCK => ClaimLock::Held,
        Err(_) => ClaimLock::Unavailable,
    }
}

/// Attempts a non-blocking exclusive lock on an open handle for Windows.
///
/// There is no `flock` on Windows; the standard library's non-blocking
/// exclusive lock is `LockFileEx` there. A clone is converted so the caller's
/// capability handle still owns the file, and the lock belongs to the
/// underlying file object rather than to the converted handle.
#[cfg(windows)]
fn probe_exclusive_lock(file: &File) -> ClaimLock {
    let Ok(owned) = file.try_clone().map(|clone| clone.into_std()) else {
        return ClaimLock::Unavailable;
    };
    match owned.try_lock() {
        Ok(()) => ClaimLock::Free,
        Err(std::fs::TryLockError::WouldBlock) => ClaimLock::Held,
        Err(std::fs::TryLockError::Error(_)) => ClaimLock::Unavailable,
    }
}

/// Locks a claim file for the whole replay.
///
/// The caller keeps `file` alive as long as the claim is held: the lock
/// belongs to the underlying file object, so a lock taken on a clone stays
/// held while that file object remains open.
pub(super) fn lock_claim_file(file: &File) -> std::io::Result<()> { lock_exclusively(file) }

/// Takes the exclusive platform lock on `file` for Unix.
#[cfg(unix)]
fn lock_exclusively(file: &File) -> std::io::Result<()> {
    rustix::fs::flock(file, rustix::fs::FlockOperation::LockExclusive)
        .map_err(|error| std::io::Error::other(format!("the claim could not be locked: {error}")))
}

/// Takes the exclusive platform lock on `file` for Windows.
#[cfg(windows)]
fn lock_exclusively(file: &File) -> std::io::Result<()> {
    file.try_clone()
        .and_then(|clone| Ok(clone.into_std()))
        .and_then(|owned| owned.lock())
        .map_err(|error| std::io::Error::other(format!("the claim could not be locked: {error}")))
}

/// Reports whether the claim file's modification time is older than `window`.
///
/// An unreadable metadata entry or a modification time in the future is not
/// stale: the reclaimer cannot prove when the body was written.
pub(super) fn stale_beyond(dir: &Dir, name: &str, window: Duration) -> bool {
    // `cap_std` reports time with its own type; convert it so the age is
    // compared against the standard clock rather than a second time type.
    let modified = dir
        .metadata(name)
        .and_then(|metadata| metadata.modified())
        .map(cap_std::time::SystemTime::into_std);
    modified.is_ok_and(|written| {
        SystemTime::now()
            .duration_since(written)
            .is_ok_and(|age| age >= window)
    })
}

/// Serializes claim creation and takeover across processes.
///
/// The guard releases the OS advisory lock when it drops, and the kernel
/// releases it when the process dies, so a crashed claimant never blocks a
/// later takeover.
#[derive(Debug)]
pub(super) struct ClaimSerialization {
    /// Handle the advisory lock is held on.
    ///
    /// The locked handle is deliberately the owned one: a lock taken on a
    /// clone is released as soon as that clone closes, which would leave the
    /// guard serializing nothing. It stays a capability handle so the lock is
    /// taken inside the filesystem policy.
    _file: cap_std::fs_utf8::File,
}

impl ClaimSerialization {
    /// Takes the advisory lock for `parent`, blocking until it is free.
    pub(super) fn acquire(dir: &Dir, parent: &Utf8Path) -> Result<Self, JournalError> {
        let path = parent.join(CLAIM_SERIALIZATION_FILE);
        let mut options = OpenOptions::new();
        options.read(true).write(true).create(true);
        #[cfg(unix)]
        options.mode(0o600);
        let file = dir
            .open_with(CLAIM_SERIALIZATION_FILE, &options)
            .map_err(|error| JournalError::io(&path, &error))?;
        lock_claim_file(&file).map_err(|error| JournalError::Io {
            path: path.clone(),
            message: error.to_string(),
        })?;
        Ok(Self { _file: file })
    }
}
