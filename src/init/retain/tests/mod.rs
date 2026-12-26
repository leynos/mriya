//! Unit tests for the retention, cleanup, and cancellation outcomes.

use std::{
    net::{IpAddr, Ipv4Addr},
    sync::{
        Arc,
        Mutex,
        atomic::{AtomicUsize, Ordering},
    },
};

use camino::Utf8PathBuf;

use super::*;
use crate::{
    backend::{BackendFuture, InstanceHandle, InstanceNetworking},
    cleanup::CleanupFailure,
    config_store::ConfigStoreError,
    init::{InitOrchestrator, InitRequest, VolumeIdSource},
    ownership::{AllocationTag, LedgerEntry, LedgerSink},
    sync::{SyncConfig, Syncer},
    test_support::ScriptedRunner,
    volume::{DeviceRef, VolumeRequest},
};

mod retention;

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
    /// Cleanup stays in flight until the caller signals it to stop.
    Pending,
}

/// Backend that records cleanup calls and reports a scripted outcome.
#[derive(Clone, Debug)]
pub(crate) struct FakeBackend {
    /// Scripted cleanup outcome.
    mode: CleanupMode,
    /// Whether `wait_for_ready` reports a reachable helper.
    helper_ready: bool,
    /// Whether `preflight` never resolves, so a test can cancel it.
    pending_preflight: bool,
    /// Counts how many times `preflight` has been entered.
    preflights_started: Arc<AtomicUsize>,
    /// Number of cleanup calls.
    cleanups: Arc<AtomicUsize>,
    /// Identifiers the ledger marked deletable when cleanup ran.
    removed: Arc<Mutex<Vec<String>>>,
    /// Identifiers the ledger marked preserved when cleanup ran.
    preserved: Arc<Mutex<Vec<String>>>,
}

impl FakeBackend {
    pub(crate) fn new(mode: CleanupMode) -> Self {
        Self {
            mode,
            helper_ready: false,
            pending_preflight: false,
            preflights_started: Arc::new(AtomicUsize::new(0)),
            cleanups: Arc::new(AtomicUsize::new(0)),
            removed: Arc::new(Mutex::new(Vec::new())),
            preserved: Arc::new(Mutex::new(Vec::new())),
        }
    }

    /// Reports a reachable helper so the work closure reaches formatting.
    pub(crate) fn with_ready_helper(mut self) -> Self {
        self.helper_ready = true;
        self
    }

    /// Keeps preflight in flight so a test can cancel during it.
    pub(crate) fn with_pending_preflight(mut self) -> Self {
        self.pending_preflight = true;
        self
    }

    /// Returns how many times `preflight` has been entered.
    pub(crate) fn preflights_started(&self) -> usize {
        self.preflights_started.load(Ordering::Relaxed)
    }

    pub(crate) fn cleanup_calls(&self) -> usize { self.cleanups.load(Ordering::Relaxed) }

    /// Returns the identifiers cleanup would delete.
    pub(crate) fn removed_ids(&self) -> Vec<String> {
        self.removed
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    /// Returns the identifiers cleanup would preserve.
    pub(crate) fn preserved_ids(&self) -> Vec<String> {
        self.preserved
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }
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
        // The count is the acknowledgement a test polls: it proves execution
        // reached preflight before the signal is sent, so the cancellation is
        // observed while preflight is pending rather than before it starts.
        self.preflights_started.fetch_add(1, Ordering::SeqCst);
        if self.pending_preflight {
            return Box::pin(async {
                std::future::pending::<()>().await;
                Err(FakeError)
            });
        }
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
        if self.helper_ready {
            return Box::pin(async {
                Ok(InstanceNetworking {
                    public_ip: IpAddr::V4(Ipv4Addr::LOCALHOST),
                    ssh_port: 22,
                })
            });
        }
        Box::pin(async { Err(FakeError) })
    }

    fn project_ssh_key_status<'a>(
        &'a self,
        _project_id: &'a str,
    ) -> BackendFuture<'a, crate::backend::ProjectKeyStatus, Self::Error> {
        Box::pin(async { Ok(crate::backend::ProjectKeyStatus::Present { count: 1 }) })
    }

    fn cleanup<'a>(
        &'a self,
        ledger: &'a ResourceLedger,
    ) -> BackendFuture<'a, crate::cleanup::CleanupReport, CleanupFailure> {
        self.cleanups.fetch_add(1, Ordering::Relaxed);
        let mode = self.mode;
        // Record what ownership-aware cleanup would do before reporting the
        // scripted outcome: the disposition is the policy under test.
        *self
            .removed
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = ledger
            .entries()
            .into_iter()
            .filter(LedgerEntry::is_deletable)
            .map(|entry| entry.resource.id().to_owned())
            .collect();
        *self
            .preserved
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = ledger
            .entries()
            .into_iter()
            .filter(|entry| !entry.is_deletable())
            .map(|entry| entry.resource.id().to_owned())
            .collect();
        Box::pin(async move {
            match mode {
                CleanupMode::Completed => Ok(crate::cleanup::CleanupReport::default()),
                CleanupMode::Failed => Err(cleanup_failure()),
                // A pending cleanup only ends when the caller's second signal
                // aborts the select in `InitOrchestrator::cleanup`; the value
                // after the never-resolving await is never observed.
                CleanupMode::Pending => {
                    std::future::pending::<()>().await;
                    Err(cleanup_failure())
                }
            }
        })
    }
}

impl VolumeBackend for FakeBackend {
    fn device_ref(&self, volume_id: &str) -> DeviceRef {
        DeviceRef::new(format!("/dev/disk/by-id/scsi-0SCW_BSSD_{volume_id}"))
    }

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

pub(crate) fn sync_config() -> SyncConfig {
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
        ssh_access: crate::sync::SshAccessSetting::ProjectKey,
        ssh_identities_only: false,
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

/// Builds a journal-backed ledger under a temporary directory.
///
/// The returned guard keeps the temporary directory alive; the tests that
/// assert whether the journal was removed hold it for that reason.
pub(crate) fn ledger_with_journal() -> (tempfile::TempDir, ResourceLedger) {
    let temp = tempfile::TempDir::new().expect("a temporary directory must be created");
    let root = Utf8PathBuf::from_path_buf(temp.path().to_path_buf())
        .expect("the temporary path must be UTF-8")
        .join("mriya")
        .join("runs");
    let store = crate::recovery::JournalStore::at_root(root);
    let tag = AllocationTag::generate();
    let journal = store
        .handle(&tag, &crate::recovery::AmbientIdentity)
        .expect("the identity is readable");
    let sink: Arc<dyn LedgerSink> = Arc::new(journal);
    let ledger = ResourceLedger::with_tag(
        crate::ownership::AllocationScope::new("fr-par-1", "project"),
        tag,
        Some(sink),
    );
    (temp, ledger)
}

pub(crate) fn ledger_with_owned_volume(sink: Option<Arc<dyn LedgerSink>>) -> ResourceLedger {
    let ledger = ResourceLedger::with_tag(
        crate::ownership::AllocationScope::new("fr-par-1", "project"),
        AllocationTag::generate(),
        sink,
    );
    // Some cases install a failing sink to exercise persistence errors; the
    // in-memory entry they expect must still be seeded, so this setup records
    // tolerantly and leaves the failure to the code under test.
    ledger.record_tolerant(
        ResourceRef::instance_volume("vol-1", "fr-par-1"),
        Disposition::Owned,
    );
    ledger
}
