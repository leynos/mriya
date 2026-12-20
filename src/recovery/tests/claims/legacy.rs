//! Legacy and aged claims are refused rather than reclaimed.
//!
//! An ownerless unlocked claim cannot prove its holder exited, and an aged
//! malformed claim may belong to a paused older writer. These cases pin that
//! refusal and that a new locked claim is never displaced by the older rule.

use rstest::rstest;

#[cfg(unix)]
use super::super::age_lock;
#[cfg(unix)]
use super::super::read_text;
#[cfg(unix)]
use super::AGED;
use super::{super::legacy_lock_path, JournalDir, journal_dir, journal_in, lock_path, write_file};

/// The subset of a new claim body the legacy owner check reads.
#[cfg(unix)]
#[derive(serde::Deserialize)]
struct LegacyClaimOwner {
    /// Recorded owner, absent on a host without `/proc`.
    #[serde(default)]
    owner: Option<crate::recovery::ProcessIdentity>,
}

#[cfg(unix)]
impl LegacyClaimOwner {
    /// Reports whether the legacy reclaimer would treat the owner as exited
    /// and take the claim over.
    fn would_reclaim(&self) -> bool {
        self.owner
            .is_some_and(|owner| owner.liveness() == crate::recovery::Liveness::Exited)
    }
}

/// The legacy claim refusal a test expects at the legacy path.
pub(super) enum Refusal {
    /// A non-fence legacy file is refused at the migration boundary.
    Unfenced,
    /// A malformed, empty, or unreadable claim is refused.
    Malformed,
}

/// What a refusal expectation checks and how to name a mismatch.
pub(super) struct RefusalExpectation<'a> {
    /// Refusal variant expected.
    pub(super) refusal: Refusal,
    /// Path the error must name.
    pub(super) legacy: &'a camino::Utf8Path,
    /// Description of the refusal for failure messages.
    pub(super) context: &'a str,
}

/// Writes an exited-owner claim body from an older build at `legacy`.
pub(super) fn write_stale_legacy(legacy: &camino::Utf8Path) {
    write_file(
        legacy,
        r#"{"owner":{"pid":4294967295,"start_time":0},"token":"stale"}"#,
    );
}

/// Claims `journal` and expects `expectation` to describe the refusal.
pub(super) fn expect_refusal(
    dir: &JournalDir,
    journal: &crate::recovery::RecoveryJournal,
    expectation: RefusalExpectation<'_>,
) -> Result<(), String> {
    let RefusalExpectation {
        refusal,
        legacy,
        context,
    } = expectation;
    let result = dir
        .store
        .claim(journal.path(), &crate::recovery::AmbientIdentity);
    let is_expected = match &result {
        Err(crate::recovery::JournalError::UnfencedLegacyClaim { path }) => {
            matches!(refusal, Refusal::Unfenced) && path == legacy
        }
        Err(crate::recovery::JournalError::MalformedClaim { path }) => {
            matches!(refusal, Refusal::Malformed) && path == legacy
        }
        _ => false,
    };
    if is_expected {
        return Ok(());
    }
    Err(format!("{context}: {result:?}"))
}

/// Reads `path` as text, naming its role in `description` on failure.
#[cfg(unix)]
pub(super) fn read_required(path: &camino::Utf8Path, description: &str) -> Result<String, String> {
    read_text(path).map_err(|error| format!("{description}: {error}"))
}

/// Parses a claim body through the legacy owner shape.
#[cfg(unix)]
fn parse_legacy_owner(body: &str, description: &str) -> Result<LegacyClaimOwner, String> {
    serde_json::from_str(body).map_err(|error| format!("{description} must be valid JSON: {error}"))
}

/// Rejects a new claim body the legacy rule would reclaim.
#[cfg(unix)]
fn reject_new_claim_body(body: &str) -> Result<(), String> {
    let claim = parse_legacy_owner(body, "a new claim")?;
    if claim.would_reclaim() {
        return Err(String::from(
            "a new claim with a live owner must not be reclaimed by the legacy rule",
        ));
    }
    Ok(())
}

/// Rejects a fence body that names any owner, which would let an older
/// reclaimer take it over.
#[cfg(unix)]
pub(super) fn ensure_fence_body_is_unowned(body: &str) -> Result<(), String> {
    let fence = parse_legacy_owner(body, "the fence")?;
    if fence.owner.is_some() {
        return Err(String::from(
            "the legacy-path fence must be valid JSON with no owner so older reclaimers leave it",
        ));
    }
    Ok(())
}

/// Claims `journal` again and fails when a second claimant is admitted.
#[cfg(unix)]
pub(super) fn expect_excluded_second_claim(
    dir: &JournalDir,
    journal: &crate::recovery::RecoveryJournal,
    message: &str,
) -> Result<(), String> {
    let second = dir
        .store
        .claim(journal.path(), &crate::recovery::AmbientIdentity)
        .map_err(|error| error.to_string())?;
    if second.is_some() {
        return Err(String::from(message));
    }
    Ok(())
}

/// Attempts the older reclaimer's exclusive create at `legacy_name`, which the
/// fence must already block.
#[cfg(unix)]
pub(super) fn expect_fence_blocks_exclusive_create(
    dir: &cap_std::fs_utf8::Dir,
    legacy_name: &str,
) -> Result<(), String> {
    let mut options = cap_std::fs_utf8::OpenOptions::new();
    options.write(true).create_new(true);
    match dir.open_with(legacy_name, &options) {
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => Ok(()),
        _ => Err(String::from(
            "the older reclaimer's exclusive create must fail on the fence",
        )),
    }
}

/// A paused older writer that created an empty claim and resumes after the
/// new reclaimer refused it keeps the file and can still write its body.
///
/// Age alone is not proof of exit, so the new reclaimer leaves the file alone;
/// the resumed writer's token is still the one the file holds afterwards.
#[cfg(unix)]
#[rstest]
fn a_paused_legacy_writer_resumes_after_the_new_reclaimer_refuses(
    journal_dir: JournalDir,
) -> Result<(), String> {
    let journal = journal_in(&journal_dir)?;
    let lock = legacy_lock_path(&journal)?;
    write_file(&lock, "");
    age_lock(&lock, AGED)?;

    expect_refusal(
        &journal_dir,
        &journal,
        RefusalExpectation {
            refusal: Refusal::Malformed,
            legacy: &lock,
            context: "the paused writer's empty claim must be refused",
        },
    )?;

    // The older writer resumes and completes the body it had started.
    write_file(&lock, r#"{"token":"legacy"}"#);
    let contents = read_required(&lock, "the claim file must be readable")?;
    if contents != r#"{"token":"legacy"}"# {
        return Err(format!(
            "the resumed legacy writer's body must remain in place: {contents:?}"
        ));
    }
    expect_refusal(
        &journal_dir,
        &journal,
        RefusalExpectation {
            refusal: Refusal::Unfenced,
            legacy: &lock,
            context: "the resumed ownerless legacy claim must be refused",
        },
    )
}

/// A new claim is never displaced by the older unlock-aware reclaimer logic.
///
/// The older build reclaims a parsed claim only when its recorded owner
/// provably exited; a new claim records the live current process (or no owner
/// on a host without `/proc`), so the legacy rule holds it. Reading the file
/// while the claim is held requires Unix advisory-lock semantics, so this
/// body-shape check runs only there.
#[cfg(unix)]
#[rstest]
fn a_legacy_reclaimer_cannot_displace_a_new_claim(journal_dir: JournalDir) -> Result<(), String> {
    let journal = journal_in(&journal_dir)?;
    let claim = lock_path(&journal)?;
    let fence = legacy_lock_path(&journal)?;
    let held = journal_dir
        .store
        .claim(journal.path(), &crate::recovery::AmbientIdentity)
        .map_err(|error| error.to_string())?
        .ok_or_else(|| String::from("the new claim must be taken"))?;
    let claim_body = read_required(&claim, "the claim file must be readable")?;
    let fence_body = read_required(&fence, "the fence file must be readable")?;
    reject_new_claim_body(&claim_body)?;
    ensure_fence_body_is_unowned(&fence_body)?;
    expect_excluded_second_claim(
        &journal_dir,
        &journal,
        "the live new claim must exclude a second new claimant",
    )?;
    drop(held);
    if claim.exists() {
        return Err(String::from(
            "the authoritative claim path must be removed when its holder drops",
        ));
    }
    if !fence.exists() {
        return Err(String::from(
            "the legacy-path fence must remain after its holder drops",
        ));
    }
    Ok(())
}

/// An ownerless claim from a build that did not lock the file cannot be proven
/// abandoned: no owner identifies its holder, so takeover is refused and the
/// claim file survives for the operator to inspect.
#[rstest]
fn a_fresh_ownerless_unlocked_claim_is_refused(journal_dir: JournalDir) -> Result<(), String> {
    let journal = journal_in(&journal_dir)?;
    let lock = legacy_lock_path(&journal)?;
    // No `locked` flag: a claim written before the lock existed.
    write_file(&lock, r#"{"token":"legacy"}"#);

    expect_refusal(
        &journal_dir,
        &journal,
        RefusalExpectation {
            refusal: Refusal::Unfenced,
            legacy: &lock,
            context: "an ownerless unlocked claim must be refused with its path",
        },
    )?;
    if !lock.exists() {
        return Err(String::from(
            "a refused legacy claim must stay in place for the operator",
        ));
    }
    Ok(())
}

/// Age alone never proves an ownerless unlocked claim abandoned: even an old
/// one is refused rather than taken over while an old holder may resume.
#[cfg(unix)]
#[rstest]
fn an_old_ownerless_unlocked_claim_is_refused(journal_dir: JournalDir) -> Result<(), String> {
    let journal = journal_in(&journal_dir)?;
    let lock = legacy_lock_path(&journal)?;
    write_file(&lock, r#"{"token":"legacy"}"#);
    age_lock(&lock, AGED)?;

    expect_refusal(
        &journal_dir,
        &journal,
        RefusalExpectation {
            refusal: Refusal::Unfenced,
            legacy: &lock,
            context: "an old ownerless unlocked claim must be refused, not reclaimed",
        },
    )
}

/// An exited-owner claim from an older build is refused as a migration
/// boundary rather than taken over.
#[rstest]
fn an_exited_owner_legacy_claim_is_refused(journal_dir: JournalDir) -> Result<(), String> {
    let journal = journal_in(&journal_dir)?;
    let legacy = legacy_lock_path(&journal)?;
    let claim = lock_path(&journal)?;
    write_stale_legacy(&legacy);

    expect_refusal(
        &journal_dir,
        &journal,
        RefusalExpectation {
            refusal: Refusal::Unfenced,
            legacy: &legacy,
            context: "an exited legacy claim must be refused at the migration boundary",
        },
    )?;
    if claim.exists() {
        return Err(String::from(
            "a refused legacy claim must not publish a new claim",
        ));
    }
    Ok(())
}
