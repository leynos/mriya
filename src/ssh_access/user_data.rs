//! Composition of the key-installation script with user-supplied user-data.
//!
//! With no user payload, the key script is sent alone, which is the
//! single-part form the live test verified. When the operator already supplies
//! a single-part payload with a recognized prefix (`#!`, `#cloud-config`,
//! `#cloud-boothook` or `#include`), the script and the payload are wrapped in
//! a MIME `multipart/mixed` document with the key part first. A payload that is
//! already MIME, or has an unrecognized prefix, is refused with guidance rather
//! than guessed at.

use std::fmt::Write as _;

use ssh_key::getrandom;

use super::SshAccessError;

/// MIME media type of the combined document.
const MULTIPART_TYPE: &str = "multipart/mixed";
/// Media type of the key script part.
const SHELL_TYPE: &str = "text/x-shellscript";
/// Media type of an arbitrary user payload part.
const USER_DATA_TYPE: &str = "text/cloud-config";
/// File name of the key script part.
///
/// The name sorts before the user part's name in the `multipart/mixed`
/// documents cloud-init is documented to process, so the key script runs first
/// even if a cloud-init version orders parts by filename.
const KEY_PART_FILENAME: &str = "00-mriya-key.sh";
/// File name of the user payload part.
const USER_PART_FILENAME: &str = "01-user-data";
/// Length in bytes of a generated MIME boundary token.
const BOUNDARY_RANDOM_BYTES: usize = 24;
/// Number of boundaries tried before giving up on finding one absent from the
/// payload. A collision is astronomically unlikely; the bound keeps a
/// pathological input from looping forever.
const BOUNDARY_ATTEMPTS: usize = 8;

/// Single-part prefixes cloud-init recognizes, in addition to `#!`.
const RECOGNIZED_PREFIXES: [&str; 3] = ["#cloud-config", "#cloud-boothook", "#include"];

/// Composes `key_script` with the optional user payload.
///
/// - No user payload: returns `key_script` alone.
/// - A single-part payload with a recognized prefix: returns a `multipart/mixed` document whose
///   first part is the key script and whose second part is the payload verbatim.
/// - Anything else: returns [`SshAccessError::UserDataComposition`] telling the operator to add the
///   key script to their own multipart document or choose another access mode.
///
/// # Errors
///
/// Returns [`SshAccessError::UserDataComposition`] for an unsupported payload
/// and [`SshAccessError::BoundaryGeneration`] if no collision-free boundary
/// can be produced.
///
/// # Examples
///
/// ```
/// use mriya::ssh_access::compose_user_data;
///
/// let script = "#!/bin/sh\nset -eu\n";
/// assert_eq!(
///     compose_user_data(script, None).expect("script alone"),
///     script
/// );
/// let combined = compose_user_data(script, Some("#cloud-config\n")).expect("recognized payload");
/// assert!(combined.starts_with("Content-Type: multipart/mixed; boundary="));
/// ```
pub fn compose_user_data(
    key_script: &str,
    user_payload: Option<&str>,
) -> Result<String, SshAccessError> {
    let Some(payload) = user_payload else {
        return Ok(key_script.to_owned());
    };

    if !is_recognized_single_part(payload) {
        return Err(SshAccessError::UserDataComposition {
            reason: describe_unsupported_payload(payload),
        });
    }

    let boundary = fresh_boundary(payload, key_script)?;
    Ok(render_multipart(&boundary, key_script, payload))
}

/// Returns whether `payload` is a single-part document cloud-init accepts.
fn is_recognized_single_part(payload: &str) -> bool {
    payload.starts_with("#!")
        || RECOGNIZED_PREFIXES
            .iter()
            .any(|prefix| payload.starts_with(prefix))
}

/// Describes why `payload` cannot be wrapped, distinguishing MIME from an
/// unrecognized prefix so the operator knows what to change.
fn describe_unsupported_payload(payload: &str) -> String {
    if payload.contains("Content-Type: multipart/") || payload.starts_with("Content-Type:") {
        String::from(
            "the configured user-data is already a MIME document; add the key-installation \
             script to that document as its first part",
        )
    } else {
        String::from(
            "the configured user-data does not start with `#!`, `#cloud-config`, \
             `#cloud-boothook` or `#include`",
        )
    }
}

/// Generates a random MIME boundary that occurs in neither the payload nor the
/// script.
fn fresh_boundary(payload: &str, key_script: &str) -> Result<String, SshAccessError> {
    for _ in 0..BOUNDARY_ATTEMPTS {
        let boundary = random_boundary()?;
        if !payload.contains(&boundary) && !key_script.contains(&boundary) {
            return Ok(boundary);
        }
    }
    Err(SshAccessError::BoundaryGeneration {
        message: String::from("every generated boundary occurred in the payload"),
    })
}

/// Generates one random boundary token.
fn random_boundary() -> Result<String, SshAccessError> {
    let mut bytes = [0_u8; BOUNDARY_RANDOM_BYTES];
    getrandom::fill(&mut bytes).map_err(|err| SshAccessError::BoundaryGeneration {
        message: err.to_string(),
    })?;
    let mut token = String::with_capacity(BOUNDARY_RANDOM_BYTES * 2 + 8);
    token.push_str("mriya--");
    for byte in bytes {
        write!(token, "{byte:02x}").map_err(|_| SshAccessError::BoundaryGeneration {
            message: String::from("writing the boundary token failed"),
        })?;
    }
    Ok(token)
}

/// Renders the `multipart/mixed` document with the key part first.
fn render_multipart(boundary: &str, key_script: &str, payload: &str) -> String {
    let mut document = String::new();
    write!(
        document,
        "Content-Type: {MULTIPART_TYPE}; boundary={boundary}\nMIME-Version: 1.0\n\n"
    )
    .ok();
    push_part(
        &mut document,
        boundary,
        &PartSpec {
            filename: KEY_PART_FILENAME,
            content_type: SHELL_TYPE,
        },
        key_script,
    );
    push_part(
        &mut document,
        boundary,
        &PartSpec {
            filename: USER_PART_FILENAME,
            content_type: USER_DATA_TYPE,
        },
        payload,
    );
    writeln!(document, "--{boundary}--").ok();
    document
}

/// The headers one MIME part carries.
struct PartSpec {
    /// File name shown in the part's `Content-Type` and `Content-Disposition`.
    filename: &'static str,
    /// Media type of the part's body.
    content_type: &'static str,
}

/// Appends one MIME part with its headers and body.
fn push_part(document: &mut String, boundary: &str, spec: &PartSpec, body: &str) {
    write!(
        document,
        "--{boundary}\n\
         Content-Type: {content_type}; name=\"{filename}\"\n\
         Content-Transfer-Encoding: 8bit\n\
         Content-Disposition: attachment; filename=\"{filename}\"\n\n",
        content_type = spec.content_type,
        filename = spec.filename,
    )
    .ok();
    document.push_str(body);
    if !body.ends_with('\n') {
        document.push('\n');
    }
    document.push('\n');
}

#[cfg(test)]
mod tests {
    //! Unit tests and property tests for user-data composition.

    use proptest::prelude::*;

    use super::*;

    /// The key script used by the composition tests.
    const SCRIPT: &str = "#!/bin/sh\nset -eu\necho installed\n";

    /// With no payload, the script is returned alone.
    #[test]
    fn no_payload_returns_the_script_alone() {
        let composed = compose_user_data(SCRIPT, None).expect("script alone");

        assert_eq!(composed, SCRIPT);
    }

    /// Each recognized prefix is wrapped in a multipart document.
    #[rstest::rstest]
    #[case::shebang("#!/bin/sh\necho user\n")]
    #[case::cloud_config("#cloud-config\npackages:\n  - jq\n")]
    #[case::cloud_boothook("#cloud-boothook\n#!/bin/sh\necho boot\n")]
    #[case::include("#include\nhttps://example.invalid/user-data\n")]
    fn recognized_prefixes_are_wrapped_in_multipart(#[case] payload: &str) {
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

        let message = error.to_string();
        assert!(
            message.contains("add the key-installation script to that document"),
            "the error must tell the operator to extend their MIME document: {message}"
        );
        assert!(
            message.contains("MRIYA_SYNC_SSH_ACCESS"),
            "the error must name the alternative modes: {message}"
        );
    }

    /// An unrecognized payload is refused with the recognized prefixes listed.
    #[test]
    fn an_unrecognized_payload_is_refused() {
        let error = compose_user_data(SCRIPT, Some("just some text\n"))
            .expect_err("unrecognized payload must be refused");

        let message = error.to_string();
        assert!(message.contains("#cloud-config"), "{message}");
        assert!(message.contains("#cloud-boothook"), "{message}");
        assert!(message.contains("#include"), "{message}");
        assert!(message.contains("MRIYA_SYNC_SSH_ACCESS"), "{message}");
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
                "--{boundary_line}\nContent-Type: {USER_DATA_TYPE}; name=\"{USER_PART_FILENAME}\"\n\
                 Content-Transfer-Encoding: 8bit\n\
                 Content-Disposition: attachment; filename=\"{USER_PART_FILENAME}\"\n\n{payload}"
            );
            prop_assert!(
                composed.contains(&expected_part),
                "the payload must appear verbatim in its part: {composed}"
            );
        }
    }
}
