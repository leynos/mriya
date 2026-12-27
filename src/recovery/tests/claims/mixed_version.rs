//! Mixed-version recovery: an older reclaimer that already loaded the journal.
//!
//! An older reclaimer reads an exited-owner claim, replaces it, confirms its
//! claim, and loads the version-1 journal before pausing. Another older
//! reclaimer displaces it; a new recovery claims the journal and publishes the
//! migration barrier; the first reclaimer then resumes. The barrier must stop
//! its restore write so old and new cleanup cannot overlap.

use camino::Utf8Path;
use rstest::rstest;
use serde::Deserialize;

use super::{
    super::{legacy_lock_path, read_text},
    JournalDir,
    journal_dir,
    journal_in,
    legacy::{ensure_fence_body_is_unowned, write_stale_legacy},
    legacy_paused::{
        journal_version,
        legacy_build_accepts,
        verify_migrated_claim,
        write_abandoned_journal,
    },
    lock_path,
};
use crate::recovery::{
    AmbientIdentity,
    JournalClaim,
    JournalError,
    JournalRecord,
    Liveness,
    ProcessIdentity,
    RecoveryJournal,
};

/// The subset of an old-format claim body the older reclaimer reads.
#[cfg(unix)]
#[derive(Deserialize)]
struct OldClaimBody {
    /// Recorded owner, absent on a host without `/proc`.
    #[serde(default)]
    owner: Option<ProcessIdentity>,
    /// Token identifying the claimant.
    #[serde(default)]
    token: Option<String>,
}

/// Reads a required path as text, naming its role on failure.
#[cfg(unix)]
fn read_required(path: &Utf8Path, role: &str) -> Result<String, String> {
    read_text(path).map_err(|error| format!("{role}: {error}"))
}

/// Parses an old-format claim body.
#[cfg(unix)]
fn parse_old_claim(path: &Utf8Path, role: &str) -> Result<OldClaimBody, String> {
    let body = read_required(path, role)?;
    serde_json::from_str(&body).map_err(|error| format!("{role} must be JSON: {error}"))
}

/// Reports whether an older reclaimer would treat `claim` as exited.
#[cfg(unix)]
fn old_reclaimer_sees_exited(claim: &OldClaimBody) -> bool {
    claim
        .owner
        .is_some_and(|owner| matches!(owner.liveness(), Ok(Liveness::Exited)))
}

/// Reports whether an older reclaimer would treat `claim` as live.
#[cfg(unix)]
fn old_reclaimer_sees_live(claim: &OldClaimBody) -> bool {
    claim
        .owner
        .is_none_or(|owner| !matches!(owner.liveness(), Ok(Liveness::Exited)))
}

/// Writes a new old-format claim at `name` with private permissions.
#[cfg(unix)]
fn write_old_claim(dir: &cap_std::fs_utf8::Dir, name: &str, body: &str) -> Result<(), String> {
    use std::io::Write as _;

    use cap_std::fs_utf8::OpenOptionsExt as _;

    let mut options = cap_std::fs_utf8::OpenOptions::new();
    options.write(true).create_new(true);
    options.mode(0o600);
    let mut file = dir
        .open_with(name, &options)
        .map_err(|error| format!("the old claim must be created: {error}"))?;
    file.write_all(body.as_bytes())
        .map_err(|error| format!("the old claim body must be written: {error}"))?;
    file.sync_all()
        .map_err(|error| format!("the old claim body must be synced: {error}"))
}

/// Writes `contents` the way an older build atomically replaced the journal.
///
/// The older build creates a same-directory temporary file and renames it over
/// the logical journal path. That rename must fail against the migration
/// barrier directory, leaving the barrier in place.
#[cfg(unix)]
fn old_atomic_write(
    dir: &cap_std::fs_utf8::Dir,
    journal_name: &str,
    contents: &str,
) -> Result<(), String> {
    use std::io::Write as _;

    use cap_std::fs_utf8::OpenOptionsExt as _;

    let temporary = format!(".{journal_name}.{}.tmp", uuid::Uuid::new_v4());
    let mut options = cap_std::fs_utf8::OpenOptions::new();
    options.write(true).create_new(true);
    options.mode(0o600);
    let mut file = dir
        .open_with(temporary.as_str(), &options)
        .map_err(|error| format!("the older restore staging file must open: {error}"))?;
    file.write_all(contents.as_bytes())
        .map_err(|error| format!("the older restore body must write: {error}"))?;
    file.sync_all()
        .map_err(|error| format!("the older restore body must sync: {error}"))?;
    drop(file);
    let result = dir
        .rename(temporary.as_str(), dir, journal_name)
        .map_err(|error| format!("the older restore rename must fail: {error}"));
    drop(dir.remove_file(temporary.as_str()));
    result
}

/// Paths shared by the older and current reclaimers of one journal.
#[cfg(unix)]
struct MixedVersion<'a> {
    /// Temporary store holding the journal.
    store_dir: &'a JournalDir,
    /// Journal under recovery.
    journal: &'a RecoveryJournal,
    /// Logical journal file name, without directory.
    journal_name: &'a str,
    /// Legacy claim path used by older builds.
    legacy: &'a Utf8Path,
    /// Legacy claim file name, without directory.
    legacy_name: &'a str,
    /// Directory holding the journal and its claim files.
    parent: &'a Utf8Path,
    /// Capability on `parent`.
    dir: cap_std::fs_utf8::Dir,
    /// New authoritative claim path.
    claim: &'a Utf8Path,
}

#[cfg(unix)]
impl<'a> MixedVersion<'a> {
    /// Builds the fixture, opening the journal directory.
    fn new(
        store_dir: &'a JournalDir,
        journal: &'a RecoveryJournal,
        legacy: &'a Utf8Path,
        claim: &'a Utf8Path,
    ) -> Result<Self, String> {
        use cap_std::{ambient_authority, fs_utf8::Dir};

        let parent = journal
            .path()
            .parent()
            .ok_or_else(|| String::from("the journal path has a parent"))?;
        let journal_name = journal
            .path()
            .file_name()
            .ok_or_else(|| String::from("the journal path has a name"))?;
        let legacy_name = legacy
            .file_name()
            .ok_or_else(|| String::from("the legacy path has a name"))?;
        let dir = Dir::open_ambient_dir(parent, ambient_authority())
            .map_err(|error| format!("the journal directory must open: {error}"))?;
        Ok(Self {
            store_dir,
            journal,
            journal_name,
            legacy,
            legacy_name,
            parent,
            dir,
            claim,
        })
    }

    /// Older reclaimer A reads the exited claim, replaces it, confirms it, and
    /// loads the version-1 journal before pausing.
    fn older_a_prepares(&self, current: ProcessIdentity) -> Result<String, String> {
        let stale = parse_old_claim(self.legacy, "the stale claim")?;
        if !old_reclaimer_sees_exited(&stale) {
            return Err(String::from(
                "the pre-existing legacy claim must record an exited owner",
            ));
        }
        let tombstone = format!(".{}.stale-a", self.legacy_name);
        self.dir
            .rename(self.legacy_name, &self.dir, tombstone.as_str())
            .map_err(|error| format!("A must displace the stale claim: {error}"))?;
        let displaced = parse_old_claim(&self.parent.join(&tombstone), "A's displaced claim")?;
        if !old_reclaimer_sees_exited(&displaced) {
            return Err(String::from(
                "A must confirm the displaced claim's owner exited",
            ));
        }
        let token = "older-claim-a";
        let body = serde_json::json!({ "owner": current, "token": token }).to_string();
        write_old_claim(&self.dir, self.legacy_name, &body)?;
        let confirmed = parse_old_claim(self.legacy, "A's confirmed claim")?;
        if confirmed.token.as_deref() != Some(token) {
            return Err(String::from("A must confirm its own claim token"));
        }
        drop(self.dir.remove_file(tombstone.as_str()));
        let contents = read_required(self.journal.path(), "A loads the version-1 journal")?;
        let loaded: JournalRecord =
            serde_json::from_str(&contents).map_err(|error| format!("A parses: {error}"))?;
        if loaded.version != 1 {
            return Err(format!(
                "A must load a version-1 journal, got version {}",
                loaded.version
            ));
        }
        Ok(contents)
    }

    /// Older reclaimer B renames A's live claim, detects it as live, creates
    /// no replacement, removes its tombstone, and leaves the legacy path
    /// absent.
    fn older_b_displaces_live_claim(&self) -> Result<(), String> {
        let tombstone = format!(".{}.stale-b", self.legacy_name);
        self.dir
            .rename(self.legacy_name, &self.dir, tombstone.as_str())
            .map_err(|error| format!("B must displace A's claim: {error}"))?;
        let displaced = parse_old_claim(&self.parent.join(&tombstone), "B's displaced claim")?;
        if !old_reclaimer_sees_live(&displaced) {
            return Err(String::from(
                "B must detect A's displaced claim as live or unidentified",
            ));
        }
        self.dir
            .remove_file(tombstone.as_str())
            .map_err(|error| format!("B must remove its tombstone: {error}"))?;
        if self.legacy.exists() {
            return Err(String::from("B must leave the legacy path absent"));
        }
        Ok(())
    }

    /// A new recovery claims the journal and publishes the migration barrier
    /// and fence.
    fn new_recovery_claims(&self) -> Result<JournalClaim, String> {
        let claim = self
            .store_dir
            .store
            .claim(self.journal.path(), &AmbientIdentity)
            .map_err(|error| error.to_string())?
            .ok_or_else(|| String::from("the new recovery must take the claim"))?;
        verify_migrated_claim(self.journal, self.claim, self.legacy)?;
        claim
            .verify_legacy_fence()
            .map_err(|error| format!("the new recovery must verify its fence: {error}"))?;
        let fence_body = read_required(self.legacy, "the fence must be readable")?;
        ensure_fence_body_is_unowned(&fence_body)?;
        Ok(claim)
    }

    /// A resumes with its already-loaded record; its restore write cannot
    /// replace the barrier and it cannot read the barrier as a journal.
    fn assert_older_restore_blocked(&self, loaded_contents: &str) -> Result<(), String> {
        if old_atomic_write(&self.dir, self.journal_name, loaded_contents).is_ok() {
            return Err(String::from(
                "an older restore write must not replace the migration barrier",
            ));
        }
        if self.dir.read_to_string(self.journal_name).is_ok() {
            return Err(String::from(
                "an older build must not be able to read the barrier as a journal",
            ));
        }
        if legacy_build_accepts(self.journal.path())? {
            return Err(String::from(
                "an older build must not accept the migrated journal",
            ));
        }
        self.assert_barrier_intact("the migration barrier must remain a directory")
    }

    /// Asserts the journal path is still a version-2 barrier directory.
    fn assert_barrier_intact(&self, message: &str) -> Result<(), String> {
        if !self.journal.path().is_dir() {
            return Err(String::from(message));
        }
        if journal_version(self.journal.path())? != 2 {
            return Err(String::from("the migrated record must keep version 2"));
        }
        Ok(())
    }

    /// The new build loads the migrated record while the new claim excludes a
    /// second claimant.
    fn assert_new_build_and_claim(&self) -> Result<(), String> {
        let migrated = self
            .store_dir
            .store
            .load(self.journal.path())
            .map_err(|error| format!("the migrated journal must load: {error}"))?;
        if migrated.version != 2 {
            return Err(format!(
                "the new build must load version 2, got {}",
                migrated.version
            ));
        }
        if self
            .store_dir
            .store
            .claim(self.journal.path(), &AmbientIdentity)
            .map_err(|error| error.to_string())?
            .is_some()
        {
            return Err(String::from(
                "the new recovery's claim must exclude a second claimant",
            ));
        }
        Ok(())
    }

    /// A's older claim release removes the fence; the barrier and exclusive
    /// claim survive, and replay verifies a missing fence before cleanup.
    fn assert_older_release_cannot_undo_barrier(
        &self,
        new_claim: &JournalClaim,
    ) -> Result<(), String> {
        self.dir
            .remove_file(self.legacy_name)
            .map_err(|error| format!("A's old claim release must remove the fence: {error}"))?;
        match new_claim.verify_legacy_fence() {
            Err(JournalError::MissingLegacyFence { path }) if path == self.legacy => {}
            other => {
                return Err(format!(
                    "a fence removed after verification must be reported: {other:?}"
                ));
            }
        }
        let second = self
            .store_dir
            .store
            .claim(self.journal.path(), &AmbientIdentity)
            .map_err(|error| error.to_string())?;
        if second.is_some() {
            return Err(String::from(
                "the held claim must still exclude every second claimant",
            ));
        }
        if !self.legacy.exists() {
            return Err(String::from(
                "a new claim attempt must re-publish the legacy fence",
            ));
        }
        self.assert_barrier_intact("releasing an older claim must not undo the barrier")
    }
}

/// Scenario: two older reclaimers read the same exited-owner claim. A replaces
/// it, confirms its claim, loads the version-1 journal, and pauses before
/// restoring its ledger. B displaces A's claim. A new recovery claims and
/// migrates the journal, then A resumes with its already-loaded record.
///
/// Invariant: the new recovery publishes the migration barrier before granting
/// its claim; A's older restore write cannot replace the barrier directory, so
/// A cannot start cleanup; the barrier remains loadable by the new build and
/// invisible to the older build; and the new claim stays exclusive. A's older
/// claim release can remove the legacy-path fence, but that cannot undo the
/// barrier or allow an older cleanup beside the new claim.
#[cfg(unix)]
#[rstest]
fn an_older_reclaimer_that_loaded_the_journal_cannot_undo_the_barrier(
    journal_dir: JournalDir,
) -> Result<(), String> {
    let Ok(current) = ProcessIdentity::current() else {
        // Without `/proc` the older build itself cannot prove the stale owner
        // exited, so the reclaim ordering this scenario models is unreachable.
        return Ok(());
    };
    let journal = journal_in(&journal_dir)?;
    write_abandoned_journal(&journal)?;
    let legacy = legacy_lock_path(&journal)?;
    let claim_path = lock_path(&journal)?;
    write_stale_legacy(&legacy);
    let fixture = MixedVersion::new(&journal_dir, &journal, &legacy, &claim_path)?;

    let loaded_contents = fixture.older_a_prepares(current)?;
    fixture.older_b_displaces_live_claim()?;
    let new_claim = fixture.new_recovery_claims()?;
    fixture.assert_older_restore_blocked(&loaded_contents)?;
    fixture.assert_new_build_and_claim()?;
    fixture.assert_older_release_cannot_undo_barrier(&new_claim)?;
    drop(new_claim);
    fixture.assert_barrier_intact("releasing the new claim must not undo the barrier")
}
