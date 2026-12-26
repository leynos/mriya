//! Confirming a newly created claim and releasing it without a takeover race.
//!
//! A claim is confirmed from the locked handle that wrote it, and its drop
//! holds the same directory serialization as creation and takeover so another
//! claimant cannot replace the file between releasing the lock and removing it.

use camino::Utf8Path;
use cap_std::fs_utf8::{Dir, File};

use super::{
    super::store::{file_name, open_parent_if_present},
    JournalClaim,
    body::read_locked_claim,
    lock::{ClaimFileLock, ClaimSerialization},
};

/// Returns the claim when the locked handle still carries `token`.
///
/// The body is read from the locked handle rather than reopened: on Windows an
/// exclusive lock blocks a second handle. The locked handle is kept on the
/// claim so the kernel holds the exclusive lock for the whole replay: a later
/// claimant that can take the lock proves this one exited, and one that cannot
/// proves it is still running.
pub(super) fn confirmed_claim(
    lock_path: &Utf8Path,
    token: &str,
    mut lock: File,
    file_lock: ClaimFileLock,
) -> Option<JournalClaim> {
    let is_ours = read_locked_claim(&mut lock)
        .and_then(|claim| claim.token)
        .is_some_and(|written| written == token);
    if !is_ours {
        // A claim that no longer carries this process's token is not held, so
        // the lock is dropped rather than leaked.
        return None;
    }
    Some(JournalClaim {
        path: lock_path.to_path_buf(),
        lock: Some(lock),
        file_lock: Some(file_lock),
    })
}

/// Removes the claim file while holding the directory serialization lock.
///
/// The claim handles stay alive until the serialization is acquired, so no
/// reclaimer can see the claim unlocked and replace it before this drop
/// removes the pathname. The lock is taken in a blocking manner because `Drop`
/// cannot return an error.
impl Drop for JournalClaim {
    fn drop(&mut self) {
        let guard = removal_guard(&self.path);
        self.file_lock = None;
        drop(self.lock.take());
        if let Some((dir, _serialization)) = guard
            && let Ok(name) = file_name(&self.path)
        {
            drop(dir.remove_file(name));
        }
    }
}

/// Acquires the serialization that makes removing the claim file safe.
///
/// When the parent directory cannot be opened or the serialization lock cannot
/// be taken, the claim handles still release, but the file is left in place: an
/// unlocked file that records `locked: true` is reclaimable at once by the next
/// recovery, whereas removing it without serialization could delete a
/// replacement another claimant had just created.
fn removal_guard(path: &Utf8Path) -> Option<(Dir, ClaimSerialization)> {
    let dir = open_parent_if_present(path).ok().flatten()?;
    let parent = path
        .parent()
        .filter(|parent| !parent.as_str().is_empty())
        .unwrap_or_else(|| Utf8Path::new("."));
    let serialization = ClaimSerialization::acquire(&dir, parent).ok()?;
    Some((dir, serialization))
}
