//! Replay-loop behaviour for `mriya recover`, driven through scripted ports.

use std::{
    collections::VecDeque,
    sync::{Mutex, PoisonError},
};

use mriya::{
    AllocationScope,
    AllocationTag,
    Cancellation,
    CleanupFailure,
    CleanupReport,
    JournalRecord,
    JournalStore,
    ResourceLedger,
    Signal,
    backend::BackendFuture,
};
use tempfile::TempDir;

use super::{recover_exit_code, replay_journals};
use crate::cli_state::recovery::{EffectiveVolumeId, JournalCleanup, Recovery, ReplayStep};

/// One scripted cleanup result.
enum Outcome {
    /// Verified cleanup with no warnings.
    Settled,
}

/// Cleanup port returning the scripted outcomes in order.
struct ScriptedCleanup {
    outcomes: Mutex<VecDeque<Outcome>>,
}

impl ScriptedCleanup {
    fn new(outcomes: impl IntoIterator<Item = Outcome>) -> Self {
        Self {
            outcomes: Mutex::new(outcomes.into_iter().collect()),
        }
    }
}

impl JournalCleanup for ScriptedCleanup {
    fn cleanup<'a>(
        &'a self,
        _ledger: &'a ResourceLedger,
    ) -> BackendFuture<'a, CleanupReport, CleanupFailure> {
        let outcome = self
            .outcomes
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .pop_front();
        Box::pin(async move {
            // Every scripted outcome is a verified cleanup: the
            // interruption cases stop before cleanup is reached.
            let _ = outcome;
            Ok(CleanupReport::default())
        })
    }
}

/// Configuration port reporting no configured cache.
struct NoVolume;

impl EffectiveVolumeId for NoVolume {
    fn effective_volume_id(&self) -> Result<Option<String>, String> { Ok(None) }
}

/// Writes one empty journal and returns its path.
pub(super) fn write_empty_journal(store: &JournalStore) -> Result<camino::Utf8PathBuf, String> {
    let tag = AllocationTag::generate();
    let record = JournalRecord {
        version: 1,
        allocation: tag.clone().into(),
        scope: AllocationScope::new("fr-par-1", "project").into(),
        entries: Vec::new(),
        outcome_unknown: false,
        pending_create: None,
        format_pending: false,
        format_pending_volume: None,
        reported_root_id: None,
        attachment_uncertain: None,
        root_unproven: false,
        public_addresses_unaccounted: false,
        unaccounted_public_addresses: Vec::new(),
        owner: None,
    };
    let path = store.journal_path(&tag);
    let parent = path
        .parent()
        .ok_or_else(|| String::from("the journal has a parent"))?;
    cap_std::fs_utf8::Dir::create_ambient_dir_all(parent, cap_std::ambient_authority())
        .map_err(|error| format!("the journal directory must be created: {error}"))?;
    let dir = cap_std::fs_utf8::Dir::open_ambient_dir(parent, cap_std::ambient_authority())
        .map_err(|error| format!("the journal directory must open: {error}"))?;
    let contents = serde_json::to_string(&record).map_err(|error| format!("serialize: {error}"))?;
    dir.write(
        path.file_name()
            .ok_or_else(|| String::from("the journal has a name"))?,
        contents,
    )
    .map_err(|error| format!("the journal must be written: {error}"))?;
    Ok(path)
}

/// A temporary store and one empty journal it holds.
fn store_with_journal() -> Result<(TempDir, JournalStore, camino::Utf8PathBuf), String> {
    let temp = TempDir::new().map_err(|error| format!("tempdir: {error}"))?;
    let root = camino::Utf8PathBuf::from_path_buf(temp.path().to_path_buf())
        .map_err(|path| format!("the temporary path must be UTF-8: {path:?}"))?
        .join("mriya")
        .join("runs");
    let store = JournalStore::at_root(root);
    let path = write_empty_journal(&store)?;
    Ok((temp, store, path))
}

/// An ownerless journal replayed with force settles, and a settled set
/// exits 0.
#[tokio::test]
async fn a_forced_ownerless_journal_settles_and_exits_zero() -> Result<(), String> {
    let (_temp, store, path) = store_with_journal()?;
    let backend = ScriptedCleanup::new([Outcome::Settled]);
    let config = NoVolume;
    let recovery: Recovery<'_, ScriptedCleanup, NoVolume> = Recovery {
        store: &store,
        backend: &backend,
        config: &config,
        configured: None,
        force: true,
        identity: &mriya::recovery::AmbientIdentity,
        root_resolutions: &[],
        address_resolutions: &[],
    };
    let mut output = Vec::new();

    let status = replay_journals(
        &recovery,
        std::slice::from_ref(&path),
        &Cancellation::never(),
        &mut output,
    )
    .await
    .map_err(|error| error.to_string())?;

    if status != 0 {
        return Err(format!("a settled journal must exit 0, got {status}"));
    }
    if path.exists() {
        return Err(String::from("a settled journal must be removed"));
    }
    Ok(())
}

/// An ownerless journal kept without force exits 1 and stays on disk.
#[tokio::test]
async fn a_kept_ownerless_journal_exits_one() -> Result<(), String> {
    let (_temp, store, path) = store_with_journal()?;
    let backend = ScriptedCleanup::new([]);
    let config = NoVolume;
    let recovery: Recovery<'_, ScriptedCleanup, NoVolume> = Recovery {
        store: &store,
        backend: &backend,
        config: &config,
        configured: None,
        force: false,
        identity: &mriya::recovery::AmbientIdentity,
        root_resolutions: &[],
        address_resolutions: &[],
    };
    let mut output = Vec::new();

    let status = replay_journals(
        &recovery,
        std::slice::from_ref(&path),
        &Cancellation::never(),
        &mut output,
    )
    .await
    .map_err(|error| error.to_string())?;

    if status != 1 {
        return Err(format!("a kept journal must exit 1, got {status}"));
    }
    let rendered = String::from_utf8(output).map_err(|error| error.to_string())?;
    if !rendered.contains("journal kept at") {
        return Err(format!("the kept journal must be named: {rendered}"));
    }
    if !path.exists() {
        return Err(String::from("a kept journal must remain on disk"));
    }
    Ok(())
}

/// A signal before the first replay stops the loop and exits with its
/// status, without contacting cleanup.
#[tokio::test]
async fn a_signal_before_replay_exits_with_the_signal_status() -> Result<(), String> {
    let (_temp, store, path) = store_with_journal()?;
    let backend = ScriptedCleanup::new([]);
    let config = NoVolume;
    let recovery: Recovery<'_, ScriptedCleanup, NoVolume> = Recovery {
        store: &store,
        backend: &backend,
        config: &config,
        configured: None,
        force: true,
        identity: &mriya::recovery::AmbientIdentity,
        root_resolutions: &[],
        address_resolutions: &[],
    };
    let (handle, cancellation) = mriya::CancelHandle::channel(no_termination);
    handle.cancel(Signal::Terminate);
    let mut output = Vec::new();

    let status = replay_journals(
        &recovery,
        std::slice::from_ref(&path),
        &cancellation,
        &mut output,
    )
    .await
    .map_err(|error| error.to_string())?;

    if status != 143 {
        return Err(format!("a SIGTERM stop must exit 143, got {status}"));
    }
    if !path.exists() {
        return Err(String::from("a stopped replay must not remove the journal"));
    }
    Ok(())
}

fn no_termination(_scope: Option<u64>) {}

/// The exit policy is a pure function of the outcomes: any kept journal is
/// a failure, any interruption is the signal status, and settled or
/// skipped journals alone succeed.
#[test]
fn the_exit_policy_maps_outcomes_to_statuses() {
    assert_eq!(recover_exit_code(&[]), 0, "no outcomes must succeed");
    assert_eq!(
        recover_exit_code(&[ReplayStep::Settled, ReplayStep::Skipped]),
        0,
        "settled and skipped journals must succeed"
    );
    assert_eq!(
        recover_exit_code(&[ReplayStep::Settled, ReplayStep::Kept(String::from("gone"))]),
        1,
        "a kept journal must be a failure"
    );
    assert_eq!(
        recover_exit_code(&[
            ReplayStep::Kept(String::from("gone")),
            ReplayStep::Interrupted(Signal::Interrupt)
        ]),
        130,
        "an interruption must report its signal status"
    );
}

mod command_seam;
