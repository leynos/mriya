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
/// Media type cloud-init expects for a `#!/bin/...` script payload.
const SHELL_USER_TYPE: &str = "text/x-shellscript";
/// Media type cloud-init expects for a `#cloud-config` payload.
const CLOUD_CONFIG_TYPE: &str = "text/cloud-config";
/// Media type cloud-init expects for a `#cloud-boothook` payload.
const CLOUD_BOOKHOOK_TYPE: &str = "text/cloud-boothook";
/// Media type cloud-init expects for an `#include` payload.
const INCLUDE_URL_TYPE: &str = "text/x-include-url";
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

/// Single-part prefixes cloud-init recognizes, paired with the MIME type its
/// part must carry so the handler that understands the prefix receives it.
///
/// `#!` is checked separately because cloud-init treats any shebang as a
/// shell script. When the multipart document labels a `#!` payload as
/// `text/cloud-config`, cloud-init preserves the explicit type and hands the
/// script to its YAML handler instead of running it.
const RECOGNIZED_PREFIXES: [(&str, &str); 3] = [
    ("#cloud-config", CLOUD_CONFIG_TYPE),
    ("#cloud-boothook", CLOUD_BOOKHOOK_TYPE),
    ("#include", INCLUDE_URL_TYPE),
];

/// Composes `key_script` with the optional user payload.
///
/// - No user payload: returns `key_script` alone.
/// - A single-part payload with a recognized prefix: returns a `multipart/mixed` document whose
///   first part is the key script and whose second part is the payload verbatim, labelled with the
///   MIME type cloud-init routes to that prefix.
/// - Anything else: returns [`SshAccessError::UserDataComposition`] explaining that a manually
///   managed payload requires the `external` mode and a matching local identity.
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

    let Some(user_content_type) = recognized_mime_type(payload) else {
        return Err(SshAccessError::UserDataComposition {
            reason: describe_unsupported_payload(payload),
        });
    };

    let boundary = fresh_boundary(payload, key_script)?;
    Ok(render_multipart(
        &boundary,
        key_script,
        (payload, user_content_type),
    ))
}

/// Returns the MIME type for `payload` when it is a single-part document
/// cloud-init accepts, or `None` when it is not.
fn recognized_mime_type(payload: &str) -> Option<&'static str> {
    if payload.starts_with("#!") {
        return Some(SHELL_USER_TYPE);
    }
    RECOGNIZED_PREFIXES
        .iter()
        .find_map(|(prefix, content_type)| payload.starts_with(prefix).then_some(*content_type))
}

/// Describes why `payload` cannot be wrapped, distinguishing MIME from an
/// unrecognized prefix so the operator knows what to change.
///
/// A manually maintained MIME document fails here because any `ephemeral`
/// composition attempt expects to build the multipart wrapper itself; adding
/// the key script alone would leave the same MIME payload that fails the next
/// attempt. The guidance therefore names the access mode and identity a
/// manually managed document needs.
fn describe_unsupported_payload(payload: &str) -> String {
    if payload.contains("Content-Type: multipart/") || payload.starts_with("Content-Type:") {
        String::from(
            "the configured user-data is already a MIME document; to manage it manually, \
             install the key-installation script as its first part and set \
             MRIYA_SYNC_SSH_ACCESS=external with a matching local ssh_identity_file",
        )
    } else {
        String::from(
            "the configured user-data does not start with `#!`, `#cloud-config`, \
             `#cloud-boothook` or `#include`; set MRIYA_SYNC_SSH_ACCESS=external with a \
             matching local ssh_identity_file to use it with a manually managed key",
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
fn render_multipart(boundary: &str, key_script: &str, user_part: (&str, &'static str)) -> String {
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
    let (payload, user_content_type) = user_part;
    push_part(
        &mut document,
        boundary,
        &PartSpec {
            filename: USER_PART_FILENAME,
            content_type: user_content_type,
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

        let message = error.to_string();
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

    /// An unrecognized payload is refused with the recognized prefixes listed.
    #[test]
    fn an_unrecognized_payload_is_refused() {
        let error = compose_user_data(SCRIPT, Some("just some text\n"))
            .expect_err("unrecognized payload must be refused");

        let message = error.to_string();
        assert!(message.contains("#cloud-config"), "{message}");
        assert!(message.contains("#cloud-boothook"), "{message}");
        assert!(message.contains("#include"), "{message}");
        assert!(
            message.contains("MRIYA_SYNC_SSH_ACCESS=external"),
            "{message}"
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
}
