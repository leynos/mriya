//! Failure paths for claiming, reading, and settling journals.

use camino::Utf8Path;
use mriya::{
    Cancellation,
    CleanupReport,
    recovery::{AmbientIdentity, KeptReason},
};

use super::{
    EffectiveVolumeId,
    FakeCleanup,
    FakeOutcome,
    FakeVolumeId,
    Recovery,
    ReplayStep,
    break_journal_at,
    journal_store,
    volume_entry,
    write_journal,
};
use crate::cli_state::recovery::LiveVolumeId;

/// Writes an invalid claim body beside the journal at `path`.
fn write_blocked_claim(path: &Utf8Path) -> Result<(), String> {
    let parent = path.parent().ok_or_else(|| String::from("no parent"))?;
    let dir = cap_std::fs_utf8::Dir::open_ambient_dir(parent, cap_std::ambient_authority())
        .map_err(|err| err.to_string())?;
    let claim_name = format!(
        ".{}.claim",
        path.file_name().ok_or_else(|| String::from("no name"))?
    );
    dir.write(claim_name, "{not json")
        .map_err(|err| err.to_string())
}

/// Configuration port that breaks the journal before reporting a cache volume.
struct BreakingVolumeId {
    /// Logical journal path to make unwritable.
    path: camino::Utf8PathBuf,
}

impl EffectiveVolumeId for BreakingVolumeId {
    fn effective_volume_id(&self) -> Result<Option<String>, String> {
        break_journal_at(&self.path);
        Ok(Some(String::from("vol-cache")))
    }
}

#[tokio::test]
async fn a_journal_with_a_held_claim_is_skipped() -> Result<(), String> {
    let temp = tempfile::TempDir::new().map_err(|err| err.to_string())?;
    let store = journal_store(&temp);
    let path = write_journal(&store, vec![], false);
    let held = store
        .claim_for_replay(&path, &AmbientIdentity, true)
        .map_err(|error| error.to_string())?
        .ok_or_else(|| String::from("the first claim must be taken"))?;
    let backend = FakeCleanup::new([FakeOutcome::Report(CleanupReport::default())]);
    let config = FakeVolumeId::none();
    let recovery: Recovery<'_, FakeCleanup, FakeVolumeId> = Recovery {
        store: &store,
        backend: &backend,
        config: &config,
        configured: None,
        force: true,
        identity: &AmbientIdentity,
        root_resolutions: &[],
        address_resolutions: &[],
    };

    let result = recovery.replay_path(&path, &Cancellation::never()).await;
    drop(held);

    if !matches!(result.step, ReplayStep::Skipped) {
        return Err(format!("expected a skipped claim, got {:?}", result.step));
    }
    if result.events.is_empty() {
        return Err(String::from("a skipped claim must report an event"));
    }
    Ok(())
}

#[tokio::test]
async fn a_malformed_claim_keeps_the_journal_with_claim_failed() -> Result<(), String> {
    let temp = tempfile::TempDir::new().map_err(|err| err.to_string())?;
    let store = journal_store(&temp);
    let path = write_journal(&store, vec![], false);
    write_blocked_claim(&path)?;
    let backend = FakeCleanup::new(Vec::<FakeOutcome>::new());
    let recovery: Recovery<'_, FakeCleanup, FakeVolumeId> = Recovery {
        store: &store,
        backend: &backend,
        config: &FakeVolumeId::none(),
        configured: None,
        force: false,
        identity: &AmbientIdentity,
        root_resolutions: &[],
        address_resolutions: &[],
    };

    let result = recovery.replay_path(&path, &Cancellation::never()).await;

    if !matches!(
        result.step,
        ReplayStep::Kept(KeptReason::ClaimFailed { .. })
    ) {
        return Err(format!("expected ClaimFailed, got {:?}", result.step));
    }
    Ok(())
}

#[tokio::test]
async fn a_malformed_journal_keeps_the_journal_with_read_failed() -> Result<(), String> {
    let temp = tempfile::TempDir::new().map_err(|err| err.to_string())?;
    let store = journal_store(&temp);
    let base = camino::Utf8PathBuf::from_path_buf(temp.path().to_path_buf())
        .map_err(|path| path.display().to_string())?;
    let parent = base.join("mriya").join("runs").join("x");
    cap_std::fs_utf8::Dir::create_ambient_dir_all(&parent, cap_std::ambient_authority())
        .map_err(|err| err.to_string())?;
    let dir = cap_std::fs_utf8::Dir::open_ambient_dir(&parent, cap_std::ambient_authority())
        .map_err(|err| err.to_string())?;
    let file = "mriya-alloc-bad.json";
    dir.write(file, "not json").map_err(|err| err.to_string())?;
    let path = parent.join(file);
    let backend = FakeCleanup::new(Vec::<FakeOutcome>::new());
    let config = FakeVolumeId::none();
    let recovery: Recovery<'_, FakeCleanup, FakeVolumeId> = Recovery {
        store: &store,
        backend: &backend,
        config: &config,
        configured: None,
        force: false,
        identity: &AmbientIdentity,
        root_resolutions: &[],
        address_resolutions: &[],
    };

    let result = recovery.replay_path(&path, &Cancellation::never()).await;

    match result.step {
        ReplayStep::Kept(KeptReason::JournalReadFailed { path: kept, .. }) => {
            if kept != path {
                return Err(format!("expected path {path}, got {kept}"));
            }
        }
        other => return Err(format!("expected JournalReadFailed, got {other:?}")),
    }
    Ok(())
}

#[tokio::test]
async fn a_live_volume_id_loader_error_is_reported_as_a_string() {
    fn failing_loader() -> Result<mriya::ScalewayConfig, mriya::config::ConfigError> {
        Err(mriya::config::ConfigError::Parse(String::from(
            "bad config",
        )))
    }
    let live = LiveVolumeId::with_loader(failing_loader);

    let error = live
        .effective_volume_id()
        .expect_err("the loader error surfaces");

    assert!(error.contains("configuration parsing failed"), "{error}");
}

#[tokio::test]
async fn a_retention_unwritable_keeps_the_journal() -> Result<(), String> {
    let temp = tempfile::TempDir::new().map_err(|err| err.to_string())?;
    let store = journal_store(&temp);
    let path = write_journal(
        &store,
        vec![volume_entry("vol-cache", mriya::Disposition::Owned)],
        false,
    );
    let backend = FakeCleanup::new([FakeOutcome::Report(CleanupReport::default())]);
    let config = BreakingVolumeId { path: path.clone() };
    let recovery: Recovery<'_, FakeCleanup, BreakingVolumeId> = Recovery {
        store: &store,
        backend: &backend,
        config: &config,
        configured: None,
        force: true,
        identity: &AmbientIdentity,
        root_resolutions: &[],
        address_resolutions: &[],
    };

    let result = recovery.replay_path(&path, &Cancellation::never()).await;

    if !matches!(
        result.step,
        ReplayStep::Kept(KeptReason::RetentionUnwritable)
    ) {
        return Err(format!(
            "expected RetentionUnwritable, got {:?}",
            result.step
        ));
    }
    Ok(())
}
