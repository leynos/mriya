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

use super::{SshAccessError, multipart::MultipartDocument};

/// Media type cloud-init expects for a `#!/bin/...` script payload.
const SHELL_USER_TYPE: &str = "text/x-shellscript";
/// Media type cloud-init expects for a `#cloud-config` payload.
const CLOUD_CONFIG_TYPE: &str = "text/cloud-config";
/// Media type cloud-init expects for a `#cloud-boothook` payload.
const CLOUD_BOOKHOOK_TYPE: &str = "text/cloud-boothook";
/// Media type cloud-init expects for an `#include` payload.
const INCLUDE_URL_TYPE: &str = "text/x-include-url";
/// Length in bytes of a generated MIME boundary token.
const BOUNDARY_RANDOM_BYTES: usize = 24;
/// Number of boundaries tried before giving up on finding one absent from the
/// payload. A collision is astronomically unlikely; the bound keeps a
/// pathological input from looping forever.
const BOUNDARY_ATTEMPTS: usize = 8;

/// Single-part headers cloud-init recognizes, paired with the MIME type its
/// part must carry so the handler that understands the header receives it.
///
/// `#!` is checked separately because cloud-init treats any shebang as a
/// shell script. When the multipart document labels a `#!` payload as
/// `text/cloud-config`, cloud-init preserves the explicit type and hands the
/// script to its YAML handler instead of running it.
const RECOGNIZED_HEADERS: [(&str, &str); 3] = [
    ("#cloud-config", CLOUD_CONFIG_TYPE),
    ("#cloud-boothook", CLOUD_BOOKHOOK_TYPE),
    ("#include", INCLUDE_URL_TYPE),
];

/// Cloud-init header whose format Mriya does not compose.
const UNSUPPORTED_CLOUD_CONFIG_ARCHIVE: &str = "#cloud-config-archive";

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
    let script = KeyScript(key_script);
    let Some(raw_payload) = user_payload else {
        return Ok(script.as_str().to_owned());
    };

    let payload = UserPayload(raw_payload);
    let Some(content_type) = payload.mime_type() else {
        return Err(SshAccessError::UserDataComposition {
            reason: payload.refusal_reason(),
        });
    };

    let boundary = fresh_boundary(&payload, &script)?;
    Ok(MultipartDocument::render(
        &boundary,
        &script,
        &payload,
        content_type,
    ))
}

/// The key-installation script that must precede any user payload.
pub(super) struct KeyScript<'a>(&'a str);

impl<'a> KeyScript<'a> {
    /// Borrows the script text.
    pub(super) const fn as_str(&self) -> &'a str { self.0 }
}

/// A user-supplied cloud-init payload.
pub(super) struct UserPayload<'a>(&'a str);

impl<'a> UserPayload<'a> {
    /// Borrows the payload text.
    pub(super) const fn as_str(&self) -> &'a str { self.0 }

    /// Returns the MIME type cloud-init routes to this payload, when a
    /// recognized complete header is present on the first line.
    ///
    /// Matching the complete header matters because `#cloud-config-archive`
    /// and other variants share the `#cloud-config` prefix but use a different
    /// cloud-init format and MIME type.
    fn mime_type(&self) -> Option<&'static str> {
        let payload = self.0;
        if payload.starts_with("#!") {
            return Some(SHELL_USER_TYPE);
        }
        RECOGNIZED_HEADERS
            .iter()
            .find_map(|(header, content_type)| {
                starts_with_complete_header(payload, header).then_some(*content_type)
            })
    }

    /// Describes why the payload cannot be wrapped, distinguishing MIME, an
    /// unsupported archive, and an unrecognized header so the operator knows
    /// what to change.
    ///
    /// A manually maintained MIME document fails here because any `ephemeral`
    /// composition attempt expects to build the multipart wrapper itself;
    /// adding the key script alone would leave the same MIME payload that
    /// fails the next attempt. The guidance therefore names the access mode
    /// and identity a manually managed document needs.
    fn refusal_reason(&self) -> String {
        if self.0.contains("Content-Type: multipart/") || self.0.starts_with("Content-Type:") {
            String::from(
                "the configured user-data is already a MIME document; to manage it manually, \
                 install the key-installation script as its first part and set \
                 MRIYA_SYNC_SSH_ACCESS=external with a matching local ssh_identity_file",
            )
        } else if first_line(self.0) == UNSUPPORTED_CLOUD_CONFIG_ARCHIVE {
            format!(
                "the configured user-data uses the unsupported `{UNSUPPORTED_CLOUD_CONFIG_ARCHIVE}` \
                 header; set MRIYA_SYNC_SSH_ACCESS=external with a matching local \
                 ssh_identity_file to use it with a manually managed key"
            )
        } else {
            String::from(
                "the configured user-data does not start with a supported cloud-init header \
                 (`#!`, `#cloud-config`, `#cloud-boothook` or `#include`) as its first line; \
                 set MRIYA_SYNC_SSH_ACCESS=external with a matching local ssh_identity_file \
                 to use it with a manually managed key",
            )
        }
    }
}

/// Returns whether `payload` starts with `header` followed by the end of the
/// header line or the end of the payload.
fn starts_with_complete_header(payload: &str, header: &str) -> bool {
    payload
        .strip_prefix(header)
        .is_some_and(|rest| rest.is_empty() || rest.starts_with('\n') || rest.starts_with("\r\n"))
}

/// Returns the first line of `payload`, without its line terminator.
fn first_line(payload: &str) -> &str { payload.lines().next().unwrap_or(payload) }

/// Generates a random MIME boundary that occurs in neither the payload nor the
/// script.
fn fresh_boundary(
    payload: &UserPayload<'_>,
    key_script: &KeyScript<'_>,
) -> Result<String, SshAccessError> {
    for _ in 0..BOUNDARY_ATTEMPTS {
        let boundary = random_boundary()?;
        if !payload.as_str().contains(&boundary) && !key_script.as_str().contains(&boundary) {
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

#[cfg(test)]
mod user_data_tests;
