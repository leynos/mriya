//! Unit tests for init configuration validation and mkfs failure messages.
//!
//! Kills the init validation and mkfs failure-message survivors tracked in
//! #56.

use rstest::rstest;

use super::{
    FormatFailure,
    InitConfig,
    InitConfigError,
    InitError,
    InitRequest,
    InitRequestInputs,
    VolumeIdSource,
    format_error,
};
use crate::{ScalewayConfig, sync::SyncError, teardown::append_teardown_note};

/// Builds an init configuration with the default tier.
fn config(volume_size_gb: u32) -> InitConfig {
    InitConfig {
        volume_size_gb,
        volume_tier: String::from("sbs_5k"),
    }
}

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
    let init_config = config(20);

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
    let init_config = config(20);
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

    let result = super::guards::refuse_file_source::<std::io::Error>(&request);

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
    let init_config = config(20);
    let request = InitRequest::from_config_with_source(
        request_inputs(&scaleway, &init_config, true),
        VolumeIdSource::None,
    )
    .expect("configuration should build a request");

    let result = super::guards::refuse_file_source::<std::io::Error>(&request);

    assert!(
        result.is_ok(),
        "a forced file source should pass the guard: {result:?}"
    );
}

#[test]
fn validate_rejects_a_size_below_the_minimum() {
    let result = config(4).validate();
    assert!(
        matches!(result, Err(InitConfigError::InvalidVolumeSize)),
        "expected InvalidVolumeSize for 4 GB, got {result:?}"
    );
}

/// Checks that the minimum accepted size passes configuration validation.
#[test]
fn validate_accepts_the_minimum_volume_size() {
    let result = config(5).validate();
    assert!(result.is_ok(), "expected Ok for 5 GB size: {result:?}");
}

/// Checks that an unsupported tier is rejected with an actionable error.
#[test]
fn validate_rejects_an_unknown_volume_tier() {
    let mut init = config(20);
    init.volume_tier = String::from("b_ssd");
    let result = init.validate();
    assert!(
        matches!(result, Err(InitConfigError::InvalidVolumeTier { ref value }) if value == "b_ssd"),
        "expected InvalidVolumeTier, got {result:?}"
    );
}

/// Checks that both supported tiers parse.
#[test]
fn validate_accepts_both_supported_tiers() {
    for tier in ["sbs_5k", "sbs_15k"] {
        let mut init = config(20);
        init.volume_tier = String::from(tier);
        assert!(init.validate().is_ok(), "expected {tier} to pass");
        assert_eq!(init.tier().expect("tier parses").as_str(), tier);
    }
}

/// The exact typed error a cache-device refusal must produce.
#[derive(Clone, Copy, Debug)]
enum Refusal {
    Signature,
    RootDisk,
    NotFound,
    Ambiguous,
    RootUnknown,
    Failed,
}

impl Refusal {
    /// Reports whether `error` is this refusal's variant.
    fn matches(self, error: &InitError<std::io::Error>) -> bool {
        match self {
            Self::Signature => matches!(error, InitError::FormatSignaturePresent { .. }),
            Self::RootDisk => matches!(error, InitError::FormatRootDisk { .. }),
            Self::NotFound => matches!(error, InitError::FormatDeviceNotFound { .. }),
            Self::Ambiguous => matches!(error, InitError::FormatDeviceAmbiguous { .. }),
            Self::RootUnknown => matches!(error, InitError::FormatRootUnknown { .. }),
            Self::Failed => matches!(error, InitError::FormatFailed { .. }),
        }
    }
}

/// Covers each domain format failure and the exact error it produces.
#[rstest]
#[case(
    FormatFailure::SignaturePresent { message: String::from("signature-present DEVICE=/dev/sdb") },
    Refusal::Signature,
    "signature"
)]
#[case(
    FormatFailure::RootDisk { message: String::from("root-disk DEVICE=/dev/sda") },
    Refusal::RootDisk,
    "root"
)]
#[case(
    FormatFailure::DeviceNotFound { message: String::from("not-found DEVICE=serial:volume-1") },
    Refusal::NotFound,
    "not-found"
)]
#[case(
    FormatFailure::DeviceAmbiguous { message: String::from("ambiguous DEVICE=serial:volume-1") },
    Refusal::Ambiguous,
    "ambiguous"
)]
#[case(
    FormatFailure::RootUnknown { message: String::from("root-unknown DEVICE=/dev/sdb") },
    Refusal::RootUnknown,
    "root"
)]
#[case(
    FormatFailure::Failed { message: String::from("format-failed DEVICE=/dev/sdb") },
    Refusal::Failed,
    "format"
)]
fn format_refusals_map_to_typed_errors(
    #[case] failure: FormatFailure,
    #[case] expected: Refusal,
    #[case] marker: &str,
) {
    let diagnostic = failure.message().to_owned();
    let error = format_error::<std::io::Error>("volume-1", &failure);
    let rendered = error.to_string();
    assert!(
        rendered.contains(marker),
        "expected `{marker}` in {rendered}"
    );
    assert!(
        rendered.contains(&diagnostic),
        "expected the parsed diagnostic `{diagnostic}` in {rendered}"
    );
    assert!(rendered.contains("volume-1"), "{rendered}");
    assert!(
        expected.matches(&error),
        "expected {expected:?}, got {error:?}"
    );
}

/// Protocol and spawn failures keep their diagnostic and map to `FormatFailed`.
#[test]
fn protocol_and_spawn_failures_map_to_format_failed() {
    for failure in [
        FormatFailure::Protocol {
            message: String::from("no usable status"),
        },
        FormatFailure::Spawn {
            message: String::from("failed to execute format command: HOME is invalid"),
        },
    ] {
        let expected_message = failure.message().to_owned();
        let error = format_error::<std::io::Error>("volume-1", &failure);
        assert!(matches!(error, InitError::FormatFailed { .. }), "{error:?}");
        assert!(error.to_string().contains(&expected_message), "{error}");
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
    let note = append_teardown_note(String::from("provision failed"), Some(&teardown));
    assert_eq!(
        note,
        format!("provision failed (teardown also failed: {teardown})")
    );
}
