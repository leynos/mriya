//! Unreadable claim bodies are never reclaimed on age alone.

use rstest::rstest;

use super::{super::age_lock, JournalDir, journal_dir, journal_in, lock_path};

/// An aged claim whose body cannot be read is refused with its path.
///
/// Invalid UTF-8 makes `read_to_string` fail, which is a read error rather
/// than malformed JSON. Age proves nothing about a body the reader could not
/// inspect, so takeover must be refused and the file left for the operator.
#[cfg(unix)]
#[rstest]
fn an_old_unreadable_claim_is_refused(journal_dir: JournalDir) -> Result<(), String> {
    let journal = journal_in(&journal_dir)?;
    let lock = lock_path(&journal)?;
    let parent = lock
        .parent()
        .ok_or_else(|| String::from("the lock has a parent"))?;
    let name = lock
        .file_name()
        .ok_or_else(|| String::from("the lock has a name"))?;
    let dir = cap_std::fs_utf8::Dir::open_ambient_dir(parent, cap_std::ambient_authority())
        .map_err(|error| format!("the claim directory must open: {error}"))?;
    dir.write(name, [0xff_u8, 0xfe])
        .map_err(|error| format!("the unreadable claim must be written: {error}"))?;
    age_lock(&lock, std::time::Duration::from_secs(600))?;

    match journal_dir
        .store
        .claim(journal.path(), &crate::recovery::AmbientIdentity)
    {
        Err(crate::recovery::JournalError::MalformedClaim { path }) if path == lock => {}
        other => {
            return Err(format!(
                "an unreadable claim body must be refused with its path: {other:?}"
            ));
        }
    }
    if !lock.exists() {
        return Err(String::from(
            "an unreadable claim file must survive the refused takeover",
        ));
    }
    Ok(())
}
