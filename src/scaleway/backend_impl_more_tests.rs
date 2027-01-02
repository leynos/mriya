//! Tests for scope checks, journal failures, and backend port wrappers.

use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use rstest::rstest;

use super::{ensure_scope_matches, settle_create};
use crate::{
    backend::{Backend, InstanceHandle, InstanceRequest, ReadinessWait},
    bench::lifecycle::{LifecycleEvent, RecordingSink},
    boot_volume::BootVolumeRequest,
    ownership::{
        AllocationScope,
        JournalRef,
        LedgerPersistError,
        LedgerSink,
        LedgerSnapshot,
        PendingCreate,
        ResourceLedger,
    },
    run_control::{RunControl, StopReason},
    scaleway::{ScalewayBackend, ScalewayBackendError},
    volume::{DeviceRef, VolumeBackend as _, VolumeRequest},
};

/// Journal sink whose writes can be switched to fail after setup.
#[derive(Debug, Default)]
struct ToggleSink {
    /// Whether the next write fails.
    failing: AtomicBool,
}

impl ToggleSink {
    fn new() -> Self { Self::default() }
    fn set_failing(&self, failing: bool) { self.failing.store(failing, Ordering::Relaxed); }
}

impl LedgerSink for ToggleSink {
    fn persist(&self, _snapshot: &LedgerSnapshot) -> Result<(), LedgerPersistError> {
        if self.failing.load(Ordering::Relaxed) {
            return Err(LedgerPersistError::new("disk full"));
        }
        Ok(())
    }

    fn location(&self) -> Option<JournalRef> { JournalRef::parse("/state/mriya/runs/journal.json") }
}

/// Builds a backend pointed at a closed loopback port so no provider request
/// succeeds.
fn offline_backend() -> ScalewayBackend {
    let config = crate::ScalewayConfig {
        access_key: None,
        secret_key: String::from("dummy"),
        default_organization_id: None,
        default_project_id: String::from("proj"),
        default_zone: String::from("zone"),
        default_instance_type: String::from("DEV1-S"),
        default_image: String::from("Ubuntu"),
        default_architecture: String::from("x86_64"),
        default_volume_id: None,
        boot_volume_type: None,
        boot_volume_size_gb: None,
        cloud_init_user_data: None,
        cloud_init_user_data_file: None,
    };
    ScalewayBackend::new(config)
        .expect("the test configuration validates")
        .with_api_bases(
            "http://127.0.0.1:9/instance/v1",
            "http://127.0.0.1:9/block/v1",
        )
}

fn request(zone: &str, project: &str) -> InstanceRequest {
    InstanceRequest {
        image_label: String::from("Ubuntu"),
        instance_type: String::from("DEV1-S"),
        zone: zone.to_owned(),
        project_id: project.to_owned(),
        organisation_id: None,
        architecture: String::from("x86_64"),
        volume_id: None,
        boot_volume: BootVolumeRequest::default(),
        cloud_init_user_data: None,
    }
}

fn handle() -> InstanceHandle {
    InstanceHandle {
        id: String::from("srv-1"),
        zone: String::from("zone"),
        boot_volume: None,
    }
}

#[test]
fn ensure_scope_matches_rejects_a_different_project_and_accepts_a_matching_one() {
    let ledger = ResourceLedger::in_memory(AllocationScope::new("zone", "proj"));

    let mismatch = ensure_scope_matches("zone", "other", &ledger, "server")
        .expect_err("a project mismatch must be refused");
    let ScalewayBackendError::Validation(message) = mismatch else {
        panic!("expected a validation error, got {mismatch:?}");
    };
    assert!(message.contains("request project other"), "{message}");
    assert!(message.contains("scope proj"), "{message}");
    assert!(message.contains("refusing to create a server"), "{message}");

    ensure_scope_matches("zone", "proj", &ledger, "server").expect("a matching scope is accepted");
}

#[test]
fn settle_create_marks_the_outcome_unknown_when_clearing_the_marker_fails() {
    let sink = Arc::new(ToggleSink::new());
    let ledger = ResourceLedger::with_sink(AllocationScope::new("zone", "proj"), sink.clone());
    ledger
        .mark_pending_create(PendingCreate::Server)
        .expect("the marker write succeeds");
    sink.set_failing(true);

    settle_create(&ledger);

    assert!(ledger.has_unknown_outcome());
    assert!(!ledger.warnings().is_empty(), "a warning is recorded");
}

#[test]
fn settle_create_clears_a_pending_marker_when_the_write_succeeds() {
    let ledger = ResourceLedger::in_memory(AllocationScope::new("zone", "proj"));
    ledger
        .mark_pending_create(PendingCreate::Server)
        .expect("in-memory marker");
    assert_eq!(ledger.pending_create(), Some(PendingCreate::Server));

    settle_create(&ledger);

    assert_eq!(ledger.pending_create(), None);
    assert!(!ledger.has_unknown_outcome());
}

#[tokio::test]
async fn create_refuses_a_scope_mismatch_before_any_journal_write() {
    let backend = offline_backend();
    let sink = Arc::new(ToggleSink::new());
    sink.set_failing(true);
    let ledger = ResourceLedger::with_sink(AllocationScope::new("zone", "proj"), sink);
    let error = backend
        .create(&request("zone", "other"), &ledger)
        .await
        .expect_err("a mismatched scope is refused");
    assert!(
        matches!(error, ScalewayBackendError::Validation(_)),
        "{error:?}"
    );
    assert!(ledger.pending_create().is_none());
    assert!(!ledger.has_unknown_outcome());
    assert!(ledger.warnings().is_empty(), "{:?}", ledger.warnings());
}

#[tokio::test]
async fn create_refuses_a_stopped_run_before_any_journal_write() {
    let control = RunControl::new();
    let _recorded = control.request_stop(StopReason::Interrupted);
    let backend = offline_backend().with_run_control(control);
    let sink = Arc::new(ToggleSink::new());
    sink.set_failing(true);
    let ledger = ResourceLedger::with_sink(AllocationScope::new("zone", "proj"), sink);

    let error = backend
        .create(&request("zone", "proj"), &ledger)
        .await
        .expect_err("a stopped run cannot create");

    assert!(
        matches!(
            error,
            ScalewayBackendError::Stopped(StopReason::Interrupted)
        ),
        "{error:?}"
    );
    assert!(ledger.pending_create().is_none());
    assert!(ledger.warnings().is_empty(), "{:?}", ledger.warnings());
}

#[tokio::test]
async fn wait_for_ready_controlled_wrapper_returns_a_pre_recorded_stop() {
    let backend = offline_backend();
    let control = RunControl::new();
    let _recorded = control.request_stop(StopReason::Terminated);

    let outcome =
        Backend::wait_for_ready_controlled(&backend, &handle(), Duration::from_secs(1), &control)
            .await
            .expect("a pre-recorded stop is not an error");

    assert_eq!(outcome, ReadinessWait::Stopped(StopReason::Terminated));
}

#[tokio::test]
async fn cleanup_until_wrapper_reports_a_clean_empty_ledger() {
    let backend = offline_backend();
    let ledger = ResourceLedger::in_memory(AllocationScope::new("zone", "proj"));

    let report = Backend::cleanup_until(
        &backend,
        &ledger,
        Some(std::time::Instant::now() + Duration::from_secs(5)),
    )
    .await
    .expect("an empty ledger cleans cleanly");

    assert!(report.removed.is_empty(), "{report:?}");
    assert!(report.preserved.is_empty(), "{report:?}");
    assert!(report.warnings.is_empty(), "{report:?}");
}

#[test]
fn device_ref_uses_the_block_storage_by_id_path() {
    let backend = offline_backend();

    assert_eq!(
        backend.device_ref(" vol-123 ").as_str(),
        "/dev/disk/by-id/scsi-0SCW_BSSD_vol-123"
    );
    assert_eq!(
        backend.device_ref("vol-456").as_str(),
        DeviceRef::new(String::from("/dev/disk/by-id/scsi-0SCW_BSSD_vol-456")).as_str()
    );
}

#[tokio::test]
async fn create_volume_refuses_a_scope_mismatch() {
    let backend = offline_backend();
    let ledger = ResourceLedger::in_memory(AllocationScope::new("zone", "proj"));
    let request = VolumeRequest::new("cache", 1_000, "zone", "other");

    let error = backend
        .create_volume(&request, &ledger)
        .await
        .expect_err("a mismatched project is refused");

    assert!(
        matches!(error, ScalewayBackendError::Validation(_)),
        "{error:?}"
    );
}

#[tokio::test]
async fn destroy_reports_an_unverified_teardown_when_the_delete_fails() {
    let sink = Arc::new(RecordingSink::default());
    let backend = offline_backend().with_lifecycle_sink(sink.clone());

    let error = Backend::destroy(&backend, handle())
        .await
        .expect_err("the offline delete fails");

    assert!(
        matches!(error, ScalewayBackendError::Provider { .. }),
        "{error:?}"
    );
    let events = sink.events();
    assert!(
        events
            .iter()
            .any(|event| matches!(event, LifecycleEvent::TeardownRequested { .. })),
        "{events:?}"
    );
    assert!(
        events
            .iter()
            .any(|event| matches!(event, LifecycleEvent::TeardownUnverified { .. })),
        "{events:?}"
    );
}

#[rstest]
#[case::plain("vol-1", "/dev/disk/by-id/scsi-0SCW_BSSD_vol-1")]
#[case::already_prefixed(
    "/dev/disk/by-id/scsi-0SCW_BSSD_vol-1",
    "/dev/disk/by-id/scsi-0SCW_BSSD_/dev/disk/by-id/scsi-0SCW_BSSD_vol-1"
)]
#[case::trimmed("  vol-1  ", "/dev/disk/by-id/scsi-0SCW_BSSD_vol-1")]
fn device_ref_formats_the_identifier(#[case] input: &str, #[case] expected: &str) {
    let backend = offline_backend();
    assert_eq!(backend.device_ref(input).as_str(), expected);
}
