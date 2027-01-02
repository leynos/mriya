//! Unit tests and property tests for user-data composition.

use proptest::prelude::*;

use super::{
    super::multipart::{KEY_PART_FILENAME, USER_PART_FILENAME},
    *,
};

const SCRIPT: &str = "#!/bin/sh\nset -eu\necho installed\n";

/// With no payload, the script is returned alone.
#[test]
fn no_payload_returns_the_script_alone() {
    let composed = compose_user_data(SCRIPT, None).expect("script alone");

    assert_eq!(composed, SCRIPT);
}

/// Each recognized prefix is wrapped in a multipart document with the
/// MIME type cloud-init routes to the handler for that prefix.
#[rstest::rstest]
#[case::shebang("#!/bin/sh\necho user\n", "text/x-shellscript")]
#[case::cloud_config("#cloud-config\npackages:\n  - jq\n", "text/cloud-config")]
#[case::cloud_boothook("#cloud-boothook\n#!/bin/sh\necho boot\n", "text/cloud-boothook")]
#[case::include("#include\nhttps://example.invalid/user-data\n", "text/x-include-url")]
fn recognized_prefixes_are_wrapped_in_multipart(
    #[case] payload: &str,
    #[case] expected_type: &str,
) {
    let composed = compose_user_data(SCRIPT, Some(payload)).expect("recognized payload");

    assert!(
        composed.starts_with("Content-Type: multipart/mixed; boundary=mriya--"),
        "unexpected document header: {composed}"
    );
    assert!(
        composed.contains("filename=\"00-mriya-key.sh\""),
        "{composed}"
    );
    assert!(composed.contains("filename=\"01-user-data\""), "{composed}");
    assert!(
        composed.contains(&format!(
            "Content-Type: {expected_type}; name=\"{USER_PART_FILENAME}\""
        )),
        "the user part must carry {expected_type}: {composed}"
    );
    assert!(
        composed.ends_with("--\n"),
        "the closing boundary ends the document"
    );
}

/// The key part comes before the user part, and its filename sorts first.
#[test]
fn the_key_part_is_first_and_sorts_first() {
    let payload = "#cloud-config\npackages: [jq]\n";
    let composed = compose_user_data(SCRIPT, Some(payload)).expect("recognized payload");

    let key_at = composed.find(KEY_PART_FILENAME).expect("key part");
    let user_at = composed.find(USER_PART_FILENAME).expect("user part");
    assert!(key_at < user_at, "the key part must come first: {composed}");
    assert!(
        KEY_PART_FILENAME < USER_PART_FILENAME,
        "the key part filename must sort first"
    );
}

/// An already-MIME payload is refused with guidance to extend it.
#[rstest::rstest]
#[case::multipart("Content-Type: multipart/mixed; boundary=abc\n\n--abc\n")]
#[case::single("Content-Type: text/cloud-config\n\n#cloud-config\n")]
fn a_mime_payload_is_refused_with_guidance(#[case] payload: &str) {
    let error = compose_user_data(SCRIPT, Some(payload)).expect_err("MIME must be refused");

    let SshAccessError::UserDataComposition { cause, detail } = &error else {
        panic!("a MIME payload must be a composition error: {error:?}");
    };
    assert_eq!(*cause, UserDataCompositionCause::AlreadyMime);
    assert!(detail.contains("already a MIME document"), "{detail}");
    let message = crate::presentation::ssh_access::render_ssh_access_error(&error);
    assert!(
        message.contains("install the key-installation script as its first part"),
        "the error must tell the operator how to manage the MIME document: {message}"
    );
    assert!(
        message.contains("MRIYA_SYNC_SSH_ACCESS=external"),
        "the error must name the external access mode: {message}"
    );
    assert!(
        message.contains("ssh_identity_file"),
        "the error must name the matching local identity: {message}"
    );
}

/// An unrecognized payload is refused with the recognized headers listed.
#[test]
fn an_unrecognized_payload_is_refused() {
    let error = compose_user_data(SCRIPT, Some("just some text\n"))
        .expect_err("unrecognized payload must be refused");

    let SshAccessError::UserDataComposition { cause, detail } = &error else {
        panic!("an unrecognized payload must be a composition error: {error:?}");
    };
    assert_eq!(*cause, UserDataCompositionCause::UnrecognizedHeader);
    assert!(detail.contains("#cloud-config"), "{detail}");
    assert!(detail.contains("#cloud-boothook"), "{detail}");
    assert!(detail.contains("#include"), "{detail}");
    let message = crate::presentation::ssh_access::render_ssh_access_error(&error);
    assert!(
        message.contains("MRIYA_SYNC_SSH_ACCESS=external"),
        "{message}"
    );
}

/// A cloud-config archive shares the `#cloud-config` prefix but uses a
/// different format and MIME type; Mriya refuses it rather than labelling
/// it `text/cloud-config`.
#[test]
fn a_cloud_config_archive_has_its_own_refusal() {
    let payload = "#cloud-config-archive\n- type: text/cloud-config\n";
    let error = compose_user_data(SCRIPT, Some(payload));

    assert!(
        error.is_err(),
        "a cloud-config archive must not be composed as text/cloud-config"
    );
    let refusal = error.expect_err("the archive is refused");
    let SshAccessError::UserDataComposition { cause, detail } = &refusal else {
        panic!("the archive must be a composition error: {refusal:?}");
    };
    assert_eq!(*cause, UserDataCompositionCause::UnsupportedArchive);
    assert!(
        detail.contains("unsupported `#cloud-config-archive` header"),
        "{detail}"
    );
    let message = crate::presentation::ssh_access::render_ssh_access_error(&refusal);
    assert!(
        message.contains("MRIYA_SYNC_SSH_ACCESS=external"),
        "{message}"
    );
}

/// Another header sharing the `#cloud-config` prefix is not mislabelled.
#[test]
fn a_cloud_config_prefix_variant_is_refused() {
    let payload = "#cloud-config-jsonp\npackages: [jq]\n";
    let error = compose_user_data(SCRIPT, Some(payload))
        .expect_err("a cloud-config variant must not be treated as cloud-config");

    let SshAccessError::UserDataComposition { cause, detail } = &error else {
        panic!("the variant must be a composition error: {error:?}");
    };
    assert_eq!(*cause, UserDataCompositionCause::UnrecognizedHeader);
    assert!(
        detail.contains("does not start with a supported cloud-init header"),
        "{detail}"
    );
}

/// A recognized header followed immediately by other text is not accepted.
#[test]
fn a_header_must_end_at_the_first_line() {
    let payload = "#cloud-config-not-a-header\n";
    let error =
        compose_user_data(SCRIPT, Some(payload)).expect_err("the variant header is refused");

    let SshAccessError::UserDataComposition { cause, detail } = &error else {
        panic!("the variant must be a composition error: {error:?}");
    };
    assert_eq!(*cause, UserDataCompositionCause::UnrecognizedHeader);
    assert!(
        detail.contains("does not start with a supported cloud-init header"),
        "{detail}"
    );
}

/// The generated boundary does not occur in the payload or the script.
#[test]
fn the_generated_boundary_is_absent_from_the_payload() {
    let payload = "#cloud-config\n# mriya--not-a-boundary\n";
    let composed = compose_user_data(SCRIPT, Some(payload)).expect("recognized payload");
    let boundary_line = composed
        .lines()
        .next()
        .and_then(|line| line.split("boundary=").nth(1))
        .expect("the header names a boundary");

    assert!(
        !payload.contains(boundary_line) && !SCRIPT.contains(boundary_line),
        "the boundary {boundary_line} must not occur in either part"
    );
}

proptest! {
    /// The user payload survives byte for byte inside its MIME part.
    #[test]
    fn the_user_payload_survives_byte_for_byte(payload in "#cloud-config\n[\\x20-\\x7e\\n]{0,400}") {
        let composed = compose_user_data(SCRIPT, Some(&payload))
            .expect("a recognized payload should compose");
        let boundary_line = composed
            .lines()
            .next()
            .and_then(|line| line.split("boundary=").nth(1))
            .expect("the header names a boundary");
        let expected_part = format!(
            "--{boundary_line}\nContent-Type: {CLOUD_CONFIG_TYPE}; name=\"{USER_PART_FILENAME}\"\n\
             Content-Transfer-Encoding: 8bit\n\
             Content-Disposition: attachment; filename=\"{USER_PART_FILENAME}\"\n\n{payload}"
        );
        prop_assert!(
            composed.contains(&expected_part),
            "the payload must appear verbatim in its part: {composed}"
        );
    }
}
