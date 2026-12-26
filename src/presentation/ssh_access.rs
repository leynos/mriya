//! Operator-facing wording for SSH access failures.
//!
//! Domain SSH access errors carry typed causes and details only. This module
//! adds the configuration-variable and credential guidance an operator needs,
//! keyed on the domain variant, so the domain never names
//! `MRIYA_SYNC_SSH_ACCESS` or a provider permission set.

use crate::{
    backend::ProjectKeyUnknownCause,
    ssh_access::{SshAccessError, SshAccessRefusal, UserDataCompositionCause},
};

/// Renders an SSH access refusal for the operator.
///
/// `NoProjectKeys` names the three fixes: register a project SSH key, choose
/// ephemeral, or choose external. `AccessUnconfirmed` quotes the provider
/// detail and names the fixes, including the IAM permission set a restricted
/// API key needs to list project keys.
///
/// # Parameters
///
/// - `refusal`: the domain refusal reported by the gate.
///
/// # Returns
///
/// The operator-facing sentence.
///
/// # Examples
///
/// ```
/// use mriya::{
///     backend::ProjectKeyUnknownCause,
///     presentation::ssh_access::render_ssh_access_refusal,
///     ssh_access::SshAccessRefusal,
/// };
///
/// let rendered = render_ssh_access_refusal(&SshAccessRefusal::NoProjectKeys);
/// assert!(rendered.contains("MRIYA_SYNC_SSH_ACCESS=ephemeral"));
/// let unconfirmed = render_ssh_access_refusal(&SshAccessRefusal::AccessUnconfirmed {
///     cause: ProjectKeyUnknownCause::Forbidden,
///     detail: String::from("HTTP 403"),
/// });
/// assert!(unconfirmed.contains("SSHKeysReadOnly"));
/// ```
#[must_use]
pub fn render_ssh_access_refusal(refusal: &SshAccessRefusal) -> String {
    match refusal {
        SshAccessRefusal::NoProjectKeys => String::from(
            "no project SSH key is registered for this project; register a project SSH key, \
             set MRIYA_SYNC_SSH_ACCESS=ephemeral, or set MRIYA_SYNC_SSH_ACCESS=external if you \
             install keys another way",
        ),
        SshAccessRefusal::AccessUnconfirmed { cause, detail } => {
            let permission = match cause {
                ProjectKeyUnknownCause::Forbidden => {
                    "grant the API key the SSHKeysReadOnly permission, or "
                }
                _ => "",
            };
            format!(
                "cannot confirm a project SSH key before allocation: {detail}; set \
                 MRIYA_SYNC_SSH_ACCESS=ephemeral, {permission}or set \
                 MRIYA_SYNC_SSH_ACCESS=external if you install keys another way"
            )
        }
    }
}

/// Returns the operator remedy for a user-data composition refusal.
const fn composition_remedy(cause: UserDataCompositionCause) -> &'static str {
    match cause {
        UserDataCompositionCause::AlreadyMime => concat!(
            "to manage it manually, install the key-installation script as its first part ",
            "and set MRIYA_SYNC_SSH_ACCESS=external with a matching local ssh_identity_file"
        ),
        UserDataCompositionCause::UnsupportedArchive
        | UserDataCompositionCause::UnrecognizedHeader => concat!(
            "set MRIYA_SYNC_SSH_ACCESS=external with a matching local ssh_identity_file ",
            "to use it with a manually managed key"
        ),
    }
}

/// Renders an SSH access preparation or gate failure for the operator.
///
/// Variants that carry domain facts only (key generation, filesystem, and
/// cleanup failures) render their own display text. Composition, identity-file
/// and gate failures append the operator guidance appropriate to their cause.
///
/// # Parameters
///
/// - `error`: the SSH access error to render.
///
/// # Returns
///
/// The operator-facing failure sentence.
///
/// # Examples
///
/// ```
/// use mriya::{presentation::ssh_access::render_ssh_access_error, ssh_access::SshAccessError};
///
/// let error = SshAccessError::IdentityFile {
///     path: String::from("~/.ssh/id_ed25519"),
///     message: String::from("No such file"),
/// };
/// let rendered = render_ssh_access_error(&error);
/// assert!(rendered.contains("MRIYA_SYNC_SSH_ACCESS=ephemeral"));
/// ```
#[must_use]
pub fn render_ssh_access_error(error: &SshAccessError) -> String {
    match error {
        SshAccessError::Refused(refusal) => render_ssh_access_refusal(refusal),
        SshAccessError::IdentityFile { path, message } => format!(
            concat!(
                "cannot read SSH identity file `{path}`: {message}; fix the path, set ",
                "MRIYA_SYNC_SSH_ACCESS=ephemeral, or configure a readable ssh_identity_file"
            ),
            path = path,
            message = message
        ),
        SshAccessError::UserDataComposition { cause, detail } => format!(
            "cannot combine the ephemeral SSH key with the configured cloud-init user-data: \
             {detail}; {remedy}",
            remedy = composition_remedy(*cause)
        ),
        other => other.to_string(),
    }
}
