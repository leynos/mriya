//! Unit tests for init configuration validation and mkfs failure messages.
//!
//! Kills the init validation and mkfs failure-message survivors tracked in
//! #56.

use rstest::rstest;

use super::{
    InitConfig,
    InitConfigError,
    InitError,
    InitErrorKind,
    InitRequest,
    InitRequestInputs,
    VolumeIdSource,
    format::{FormatFailure, format_failure_message, format_spawn_failure},
};
use crate::{
    CancelHandle,
    ScalewayConfig,
    cancel::Signal,
    init::retain::tests::{CleanupMode, FakeBackend, FakeWriter, orchestrator, request},
    ownership::{AllocationScope, ResourceLedger},
    sync::{RemoteCommandOutput, SyncError},
    teardown::append_teardown_note,
};

/// A valid Scaleway configuration that carries `volume_id`, if any.
fn scaleway_with_volume(volume_id: Option<&str>) -> ScalewayConfig {
    ScalewayConfig {
        access_key: None,
        secret_key: String::from("dummy-secret"),
        default_organization_id: None,
        default_project_id: String::from("11111111-2222-3333-4444-555555555555"),
        default_zone: String::from("fr-par-1"),
        default_instance_type: String::from("DEV1-S"),
        default_image: String::from("Ubuntu 24.04 Noble Numbat"),
        default_architecture: String::from("x86_64"),
        boot_volume_type: None,
        boot_volume_size_gb: None,
        default_volume_id: volume_id.map(str::to_owned),
        cloud_init_user_data: None,
        cloud_init_user_data_file: None,
        max_lifetime_minutes: 120,
    }
}

/// Builds the loaded-configuration inputs a request constructor takes.
fn request_inputs<'a>(
    scaleway: &'a ScalewayConfig,
    init_config: &'a InitConfig,
    overwrite_existing_volume_id: bool,
) -> InitRequestInputs<'a> {
    InitRequestInputs {
        scaleway,
        init_config,
        project_name: "project",
        overwrite_existing_volume_id,
    }
}

/// The constructor records the file source only for a usable resolved ID; a
/// blank value records nothing.
#[rstest]
#[case(Some("file-volume"), VolumeIdSource::File, Some("file-volume"))]
#[case(Some("   "), VolumeIdSource::None, None)]
fn from_config_with_source_records_the_usable_id(
    #[case] configured: Option<&str>,
    #[case] expected_source: VolumeIdSource,
    #[case] expected_id: Option<&str>,
) {
    let scaleway = scaleway_with_volume(configured);
    let init_config = InitConfig { volume_size_gb: 20 };

    let request = InitRequest::from_config_with_source(
        request_inputs(&scaleway, &init_config, false),
        VolumeIdSource::None,
    )
    .expect("configuration should build a request");

    assert_eq!(request.volume_id_source(), &expected_source);
    assert_eq!(request.configured_volume_id(), expected_id);
}

/// A file source without a recorded ID is malformed, so the guard refuses it
/// with and without `--force` rather than letting it past the overwrite check.
#[rstest]
#[case(false)]
#[case(true)]
fn file_source_without_a_configured_id_is_refused(#[case] overwrite_existing_volume_id: bool) {
    let scaleway = scaleway_with_volume(None);
    let init_config = InitConfig { volume_size_gb: 20 };
    let parts = InitRequest::from_config_with_source(
        request_inputs(&scaleway, &init_config, overwrite_existing_volume_id),
        VolumeIdSource::None,
    )
    .expect("configuration should build a request");
    let request = InitRequest::new(
        parts.volume,
        parts.instance_request,
        overwrite_existing_volume_id,
        VolumeIdSource::File,
    );

    let result = super::refuse_file_source::<std::io::Error>(&request);

    assert!(
        matches!(result, Err(super::InitError::FileVolumeIdSourceWithoutId)),
        "expected the malformed-source refusal with force={overwrite_existing_volume_id}, \
         got {result:?}"
    );
}

/// A file source that carries its configured ID is allowed when overwriting
/// was requested; this is the positive control for the malformed-source case.
#[test]
fn file_source_with_a_configured_id_is_allowed_with_force() {
    let scaleway = scaleway_with_volume(Some("file-volume"));
    let init_config = InitConfig { volume_size_gb: 20 };
    let request = InitRequest::from_config_with_source(
        request_inputs(&scaleway, &init_config, true),
        VolumeIdSource::None,
    )
    .expect("configuration should build a request");

    let result = super::refuse_file_source::<std::io::Error>(&request);

    assert!(
        result.is_ok(),
        "a forced file source should pass the guard: {result:?}"
    );
}

#[test]
fn validate_rejects_zero_volume_size() {
    let config = InitConfig { volume_size_gb: 0 };
    let result = config.validate();
    assert!(
        matches!(result, Err(InitConfigError::InvalidVolumeSize)),
        "expected InvalidVolumeSize for zero size, got {result:?}"
    );
}

/// Checks that a non-zero volume size passes configuration validation.
#[test]
fn validate_accepts_non_zero_volume_size() {
    let config = InitConfig { volume_size_gb: 20 };
    let result = config.validate();
    assert!(result.is_ok(), "expected Ok for non-zero size: {result:?}");
}

/// Covers present and missing `mkfs` exit statuses, with and without stderr.
#[rstest]
#[case(Some(1), "", "mkfs.ext4 exited with status 1")]
#[case(Some(1), "boom\n", "mkfs.ext4 exited with status 1: boom")]
#[case(None, "", "mkfs.ext4 terminated without an exit status")]
#[case(None, "boom\n", "mkfs.ext4 terminated without an exit status: boom")]
fn format_failure_message_covers_every_arm(
    #[case] exit_code: Option<i32>,
    #[case] stderr: &str,
    #[case] expected: &str,
) {
    let output = RemoteCommandOutput {
        exit_code,
        stdout: String::new(),
        stderr: stderr.to_owned(),
        wrapper: crate::sync::WrapperOutcome::WorkloadFinished,
    };
    assert_eq!(format_failure_message(&output), expected);
}

/// Verifies the public display text for a formatting failure.
#[test]
fn format_failure_display_writes_the_message() {
    let failure = FormatFailure {
        message: String::from("mkfs.ext4 exited with status 1"),
        source: None,
    };
    assert_eq!(failure.to_string(), "mkfs.ext4 exited with status 1");
}

/// Proves the `init` diagnostic keeps the cause and the remedy.
///
/// `write_error` prints only the outermost `Display` and no cause chain, so a
/// message that stored the `SyncError` without rendering it would report a bare
/// format failure. The three fragments are what a user needs to stop looking
/// for a broken volume and fix `HOME` instead.
#[test]
fn format_failure_names_the_unusable_home() {
    let failure = format_spawn_failure(SyncError::HomeUnavailable {
        path: String::from("~/keys/id"),
        source: crate::sync::HomeUnavailable,
    });

    let rendered = failure.to_string();
    for expected in [
        "~/keys/id",
        "HOME is set to a value that is not valid UTF-8",
        "configure an absolute ssh_identity_file",
    ] {
        assert!(
            rendered.contains(expected),
            "`{expected}` should appear in the diagnostic: {rendered}"
        );
    }
}

/// Ensures successful teardown leaves the original provisioning error intact.
#[test]
fn append_teardown_note_returns_message_unchanged_without_error() {
    let note = append_teardown_note::<SyncError>(String::from("provision failed"), None);
    assert_eq!(note, "provision failed");
}

/// Checks that teardown failure is appended without replacing the primary
/// error.
#[test]
fn append_teardown_note_appends_teardown_failure() {
    let teardown = SyncError::InvalidConfig {
        field: String::from("ssh_user"),
    };
    let note =
        crate::teardown::append_teardown_note(String::from("provision failed"), Some(&teardown));
    assert_eq!(
        note,
        format!("provision failed (teardown also failed: {teardown})")
    );
}

/// A signal during preflight allocates nothing, so it is reported as a
/// cancellation and must not mark the allocation outcome unknown.
///
/// The backend acknowledges entering `preflight`, and the test waits for that
/// acknowledgement before sending the signal. Otherwise the signal could be
/// published before `execute` is first polled, which would only prove the
/// cancellation is observed at entry, not that it stops a preflight already in
/// flight.
#[tokio::test]
async fn a_cancellation_during_preflight_is_observed() {
    let backend = FakeBackend::new(CleanupMode::Completed).with_pending_preflight();
    let entered = backend.clone();
    let orchestrator = orchestrator(backend, FakeWriter::new(false));
    let request = request();
    let ledger = ResourceLedger::in_memory(AllocationScope::new("fr-par-1", "project"));
    let (handle, cancellation) = CancelHandle::channel(crate::sync::kill_active_children);
    let execute = orchestrator.execute(&request, &ledger, &cancellation);
    tokio::pin!(execute);

    // Poll until preflight has started; the pending future then keeps
    // `execute` suspended inside it.
    tokio::select! {
        result = &mut execute => {
            panic!("preflight must still be pending when the signal is sent: {result:?}")
        }
        () = wait_for_preflight(&entered) => {}
    }
    assert_eq!(
        entered.preflights_started(),
        1,
        "execution must have reached preflight before cancellation"
    );

    handle.cancel(Signal::Interrupt);
    let error = tokio::time::timeout(std::time::Duration::from_secs(5), execute)
        .await
        .expect("a cancelled preflight must finish promptly")
        .expect_err("a cancelled preflight must not report success");

    assert!(
        matches!(error, InitError::Cancelled { .. }),
        "the cancellation must be reported: {error:?}"
    );
    assert!(error.to_string().contains("SIGINT"), "{error}");
    assert!(
        !ledger.has_unknown_outcome(),
        "a cancelled preflight made no allocation, so nothing may be unknown"
    );
}

/// Resolves once `backend` has entered `preflight` at least once.
async fn wait_for_preflight(backend: &FakeBackend) {
    while backend.preflights_started() == 0 {
        tokio::task::yield_now().await;
    }
}

/// An ordinary preflight failure still wins when no signal has arrived, and it
/// never reaches volume creation.
#[tokio::test]
async fn a_preflight_failure_is_reported_before_volume_creation() {
    let backend = FakeBackend::new(CleanupMode::Completed);
    let orchestrator = orchestrator(backend, FakeWriter::new(false));
    let request = request();
    let ledger = ResourceLedger::in_memory(AllocationScope::new("fr-par-1", "project"));
    let cancellation = crate::Cancellation::never();

    let error = orchestrator
        .execute(&request, &ledger, &cancellation)
        .await
        .expect_err("the fake backend rejects preflight");

    assert_eq!(error.kind(), InitErrorKind::Provision);
    assert!(
        ledger.entries().is_empty(),
        "a refused preflight must create nothing"
    );
}
