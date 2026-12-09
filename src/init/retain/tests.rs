//! Unit tests for the retention, cleanup, and cancellation outcomes.

use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};

use camino::Utf8PathBuf;
use rstest::rstest;

use super::*;
use crate::{
    Cancellation,
    backend::{BackendFuture, InstanceHandle, InstanceNetworking},
    cancel::CancelHandle,
    cleanup::CleanupFailure,
    config_store::ConfigStoreError,
    init::{InitOrchestrator, InitRequest, VolumeIdSource},
    ownership::{AllocationTag, LedgerPersistError, LedgerSink, LedgerSnapshot},
    sync::{SyncConfig, Syncer},
    test_support::ScriptedRunner,
    volume::VolumeRequest,
};

/// Provider failure raised by the fake backend.
#[derive(Debug, thiserror::Error)]
#[error("fake backend failure")]
pub(crate) struct FakeError;

/// Cleanup outcome the fake backend reports.
#[derive(Clone, Copy, Debug)]
pub(crate) enum CleanupMode {
    /// Cleanup verifies every postcondition.
    Completed,
    /// Cleanup cannot verify its postconditions.
    Failed,
}

/// Backend that records cleanup calls and reports a scripted outcome.
#[derive(Clone, Debug)]
pub(crate) struct FakeBackend {
    /// Scripted cleanup outcome.
    mode: CleanupMode,
    /// Number of cleanup calls.
    cleanups: Arc<AtomicUsize>,
}

impl FakeBackend {
    pub(crate) fn new(mode: CleanupMode) -> Self {
        Self {
            mode,
            cleanups: Arc::new(AtomicUsize::new(0)),
        }
    }

    pub(crate) fn cleanup_calls(&self) -> usize { self.cleanups.load(Ordering::Relaxed) }
}

/// The failure the fake reports when cleanup cannot verify its work.
fn cleanup_failure() -> CleanupFailure {
    let mut failure = CleanupFailure::new();
    failure.add_cause("cleanup denied");
    failure
}

impl Backend for FakeBackend {
    type Error = FakeError;

    fn preflight<'a>(
        &'a self,
        _request: &'a crate::backend::InstanceRequest,
    ) -> BackendFuture<'a, crate::boot_volume::BootVolumePlan, Self::Error> {
        Box::pin(async { Err(FakeError) })
    }

    fn destroy(&self, _handle: InstanceHandle) -> BackendFuture<'_, (), Self::Error> {
        Box::pin(async { Err(FakeError) })
    }

    fn create<'a>(
        &'a self,
        _request: &'a crate::backend::InstanceRequest,
        _ledger: &'a ResourceLedger,
    ) -> BackendFuture<'a, InstanceHandle, Self::Error> {
        Box::pin(async { Err(FakeError) })
    }

    fn wait_for_ready<'a>(
        &'a self,
        _handle: &'a InstanceHandle,
    ) -> BackendFuture<'a, InstanceNetworking, Self::Error> {
        Box::pin(async { Err(FakeError) })
    }

    fn cleanup<'a>(
        &'a self,
        _ledger: &'a ResourceLedger,
    ) -> BackendFuture<'a, crate::cleanup::CleanupReport, CleanupFailure> {
        self.cleanups.fetch_add(1, Ordering::Relaxed);
        let mode = self.mode;
        Box::pin(async move {
            match mode {
                CleanupMode::Completed => Ok(crate::cleanup::CleanupReport::default()),
                CleanupMode::Failed => Err(cleanup_failure()),
            }
        })
    }
}

impl VolumeBackend for FakeBackend {
    fn create_volume<'a>(
        &'a self,
        _request: &'a VolumeRequest,
        _ledger: &'a ResourceLedger,
    ) -> BackendFuture<'a, VolumeHandle, Self::Error> {
        Box::pin(async { Err(FakeError) })
    }
}

/// Configuration writer that records writes and can fail them.
#[derive(Clone, Debug)]
pub(crate) struct FakeWriter {
    /// Whether the next write fails.
    fail: bool,
    /// Number of write attempts.
    writes: Arc<AtomicUsize>,
}

impl FakeWriter {
    pub(crate) fn new(fail: bool) -> Self {
        Self {
            fail,
            writes: Arc::new(AtomicUsize::new(0)),
        }
    }

    pub(crate) fn write_attempts(&self) -> usize { self.writes.load(Ordering::Relaxed) }
}

impl ConfigWriter for FakeWriter {
    fn current_volume_id(&self) -> Result<Option<String>, ConfigStoreError> { Ok(None) }

    fn write_volume_id(
        &self,
        _volume_id: &str,
        _force: bool,
    ) -> Result<Utf8PathBuf, ConfigStoreError> {
        self.writes.fetch_add(1, Ordering::Relaxed);
        if self.fail {
            return Err(ConfigStoreError::Io {
                path: Utf8PathBuf::from("mriya.toml"),
                message: String::from("simulated write failure"),
            });
        }
        Ok(Utf8PathBuf::from("mriya.toml"))
    }
}

/// Journal sink whose writes always fail.
#[derive(Debug)]
pub(crate) struct FailingSink;

impl LedgerSink for FailingSink {
    fn persist(&self, _snapshot: &LedgerSnapshot) -> Result<(), LedgerPersistError> {
        Err(LedgerPersistError::new("disk full"))
    }

    fn location(&self) -> Option<Utf8PathBuf> {
        Some(Utf8PathBuf::from("/state/mriya/runs/journal.json"))
    }
}

pub(crate) fn request() -> InitRequest {
    let instance_request = crate::backend::InstanceRequest::builder()
        .image_label("ubuntu")
        .instance_type("DEV1-S")
        .zone("fr-par-1")
        .project_id("project")
        .architecture("x86_64")
        .build()
        .expect("the request must build");
    InitRequest::new(
        VolumeRequest::new("cache", 10_000_000_000, "fr-par-1", "project"),
        instance_request,
        true,
        VolumeIdSource::None,
    )
}

pub(crate) fn volume() -> VolumeHandle {
    VolumeHandle::new(String::from("vol-1"), String::from("fr-par-1"))
}

fn sync_config() -> SyncConfig {
    SyncConfig {
        rsync_bin: String::from("rsync"),
        ssh_bin: String::from("ssh"),
        ssh_user: String::from("ubuntu"),
        remote_path: String::from("/remote"),
        ssh_batch_mode: true,
        ssh_strict_host_key_checking: false,
        ssh_known_hosts_file: String::from("/dev/null"),
        ssh_identity_file: None,
        volume_mount_path: String::from("/mriya"),
        route_build_caches: true,
        create_cache_directories: true,
    }
}

pub(crate) fn orchestrator(
    backend: FakeBackend,
    writer: FakeWriter,
) -> InitOrchestrator<FakeBackend, ScriptedRunner, FakeWriter> {
    let syncer =
        Syncer::new(sync_config(), ScriptedRunner::default()).expect("the syncer must build");
    InitOrchestrator::new(backend, syncer, writer)
}

fn ledger_with_owned_volume(sink: Option<Arc<dyn LedgerSink>>) -> ResourceLedger {
    let ledger = ResourceLedger::with_tag(
        crate::ownership::AllocationScope::new("fr-par-1", "project"),
        AllocationTag::generate(),
        sink,
    );
    ledger.record(
        ResourceRef::instance_volume("vol-1", "fr-par-1"),
        Disposition::Owned,
    );
    ledger
}

/// One scripted retention outcome.
#[derive(Clone, Copy, Debug)]
enum RetentionCase {
    /// The volume is retained and its identifier is written to configuration.
    Success,
    /// Cleanup cannot verify its postconditions.
    FailedCleanup,
    /// The configuration write fails after retention is persisted.
    ConfigWriteFailure,
    /// Persisting the retained disposition fails.
    Unpersistable,
    /// Persisting retention fails and cleanup cannot verify its work.
    UnpersistableAndFailedCleanup,
    /// A signal arrives before the outcome is written.
    Signalled,
}

impl RetentionCase {
    /// The cleanup outcome the fake backend reports.
    fn cleanup_mode(self) -> CleanupMode {
        if matches!(
            self,
            Self::FailedCleanup | Self::UnpersistableAndFailedCleanup
        ) {
            CleanupMode::Failed
        } else {
            CleanupMode::Completed
        }
    }

    /// Whether the configuration writer rejects the write.
    fn writer_fails(self) -> bool { matches!(self, Self::ConfigWriteFailure) }

    /// The journal sink this case installs, if any.
    fn sink(self) -> Option<Arc<dyn LedgerSink>> {
        matches!(
            self,
            Self::Unpersistable | Self::UnpersistableAndFailedCleanup
        )
        .then(|| Arc::new(FailingSink) as Arc<dyn LedgerSink>)
    }

    /// Builds the cancellation view, signalling it for the signal case.
    fn cancellation(self) -> (Option<CancelHandle>, Cancellation) {
        if matches!(self, Self::Signalled) {
            let (handle, cancellation) = CancelHandle::channel();
            handle.cancel(Signal::Interrupt);
            (Some(handle), cancellation)
        } else {
            (None, Cancellation::never())
        }
    }

    /// The number of configuration write attempts this case expects.
    fn expected_writes(self) -> usize {
        match self {
            Self::FailedCleanup | Self::Unpersistable | Self::UnpersistableAndFailedCleanup => 0,
            Self::Success | Self::ConfigWriteFailure | Self::Signalled => 1,
        }
    }
}

#[rstest]
#[case::success(RetentionCase::Success, None::<&[&str]>)]
#[case::failed_cleanup(
    RetentionCase::FailedCleanup,
    Some(&["retained", "cleanup"] as &[&str])
)]
#[case::config_write_failure(
    RetentionCase::ConfigWriteFailure,
    Some(&[
        "the new volume vol-1 is retained; configure it with default_volume_id = \"vol-1\" \
         or SCW_DEFAULT_VOLUME_ID=vol-1, then run `mriya recover` to confirm it",
    ] as &[&str])
)]
#[case::unpersistable(
    RetentionCase::Unpersistable,
    Some(&["retained", "journal was removed"] as &[&str])
)]
#[case::unpersistable_and_failed_cleanup(
    RetentionCase::UnpersistableAndFailedCleanup,
    Some(&["retained", "cleanup also failed", "journal was removed"] as &[&str])
)]
#[case::signalled(
    RetentionCase::Signalled,
    Some(&["SIGINT", "retained"] as &[&str])
)]
#[tokio::test]
async fn retention_reports_the_outcome_and_keeps_the_volume(
    #[case] case: RetentionCase,
    #[case] expected_fragments: Option<&[&str]>,
) {
    let backend = FakeBackend::new(case.cleanup_mode());
    let writer = FakeWriter::new(case.writer_fails());
    let orchestrator = orchestrator(backend.clone(), writer.clone());
    let request = request();
    let ledger = ledger_with_owned_volume(case.sink());
    let (_handle, cancellation) = case.cancellation();
    let context = InitContext {
        request: &request,
        ledger: &ledger,
        cancellation: &cancellation,
    };

    let result = orchestrator.finish_success(&context, &volume()).await;

    if let Some(fragments) = expected_fragments {
        let error = result.expect_err("this case must report a failure");
        let rendered = error.to_string();
        for fragment in fragments {
            assert!(
                rendered.contains(fragment),
                "`{fragment}` must appear in: {rendered}"
            );
        }
    } else {
        let outcome = result.expect("retention must succeed");
        assert_eq!(outcome.volume_id, "vol-1");
        assert_eq!(
            ledger
                .find(ResourceKind::InstanceVolume, "vol-1")
                .map(|entry| entry.disposition),
            Some(Disposition::Retained)
        );
    }
    assert_eq!(writer.write_attempts(), case.expected_writes());
    assert_eq!(backend.cleanup_calls(), 1);
}
