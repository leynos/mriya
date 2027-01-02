//! Errors and refusals for SSH access preparation.
//!
//! Two failure vocabularies live here. [`SshAccessError`] reports a local
//! failure to prepare the route: key generation, writing the private key, or
//! composing the user-data payload. [`SshAccessRefusal`] reports the
//! pre-allocation gate deciding that the `project-key` route cannot be
//! confirmed. Both carry typed causes, and both keep configuration-variable
//! and credential guidance out of the domain text: the presentation layer
//! renders the operator-facing remedies from the variant.

use thiserror::Error;

use crate::backend::{ProjectKeyStatus, ProjectKeyUnknownCause};

/// Why a configured user-data payload could not be combined with the key
/// script.
///
/// The cause is a domain value so the presentation layer can choose the
/// operator guidance without parsing the appended detail.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum UserDataCompositionCause {
    /// The payload is already a MIME document.
    AlreadyMime,
    /// The payload starts with `#cloud-config-archive`, which Mriya does not
    /// compose.
    UnsupportedArchive,
    /// The payload's first line is not a recognized cloud-init header.
    UnrecognizedHeader,
}

/// Why Mriya cannot proceed with the configured SSH access mode.
///
/// The two variants are deliberately distinct: a confirmed empty project-key
/// listing is not the same condition as a listing that could not be read, and
/// reporting the second as the first would tell an operator who has keys that
/// they have none.
///
/// # Examples
///
/// ```
/// use mriya::{backend::ProjectKeyUnknownCause, ssh_access::SshAccessRefusal};
///
/// let refusal = SshAccessRefusal::NoProjectKeys;
/// assert!(refusal.to_string().contains("no project SSH key"));
///
/// let unknown = SshAccessRefusal::AccessUnconfirmed {
///     cause: ProjectKeyUnknownCause::Forbidden,
///     detail: String::from("permission denied"),
/// };
/// assert!(!unknown.to_string().contains("no project SSH key"));
/// ```
#[derive(Clone, Debug, Eq, Error, PartialEq)]
pub enum SshAccessRefusal {
    /// The provider confirmed that the project has no enabled SSH keys.
    #[error("no project SSH key is registered for this project")]
    NoProjectKeys,
    /// Mriya could not confirm whether the project has an enabled key.
    ///
    /// The detail is quoted verbatim so an operator can see the provider's
    /// message, and the message never claims the project has no keys.
    #[error("cannot confirm a project SSH key before allocation: {detail}")]
    AccessUnconfirmed {
        /// Domain cause the gate can act on without parsing text.
        cause: ProjectKeyUnknownCause,
        /// Provider detail or consistency failure that explains the cause.
        detail: String,
    },
}

impl SshAccessRefusal {
    /// Returns the domain cause when the listing could not be confirmed.
    ///
    /// For example, `NoProjectKeys` returns `None`, while `AccessUnconfirmed`
    /// returns the cause the backend reported.
    #[must_use]
    pub const fn cause(&self) -> Option<ProjectKeyUnknownCause> {
        match self {
            Self::AccessUnconfirmed { cause, .. } => Some(*cause),
            Self::NoProjectKeys => None,
        }
    }
}

/// Errors raised while preparing an ephemeral SSH route.
///
/// Every variant names the step that failed so a failure before allocation is
/// actionable without a backtrace.
#[derive(Clone, Debug, Error, Eq, PartialEq)]
pub enum SshAccessError {
    /// The operating system's random source could not supply key material.
    #[error("failed to generate the ephemeral SSH key: {message}")]
    KeyGeneration {
        /// Underlying randomness failure.
        message: String,
    },
    /// The private key could not be encoded as OpenSSH text.
    #[error("failed to encode the ephemeral SSH private key: {message}")]
    KeyEncoding {
        /// Underlying encoding failure.
        message: String,
    },
    /// The private temporary directory could not be created.
    #[error("failed to create a private directory for the ephemeral SSH key: {message}")]
    TempDirectory {
        /// Underlying filesystem failure.
        message: String,
    },
    /// The private key file could not be written.
    #[error("failed to write the ephemeral SSH private key: {message}")]
    KeyWrite {
        /// Underlying filesystem failure.
        message: String,
    },
    /// The private key file permissions could not be restricted.
    #[error("failed to set permissions on the ephemeral SSH private key: {message}")]
    KeyPermissions {
        /// Underlying filesystem failure.
        message: String,
    },
    /// A random MIME boundary absent from the payload could not be generated.
    #[error("failed to generate a MIME boundary for the ephemeral SSH key user-data: {message}")]
    BoundaryGeneration {
        /// Underlying randomness failure or collision description.
        message: String,
    },
    /// The user-data payload could not be combined with the key script.
    ///
    /// A manually maintained MIME document cannot be merged automatically:
    /// keeping `ephemeral` after adding the key script by hand would fail the
    /// same composition check on the next attempt, so the presentation layer
    /// renders the guidance from [`Self::UserDataComposition::cause`].
    #[error(
        "cannot combine the ephemeral SSH key with the configured cloud-init user-data: {detail}"
    )]
    UserDataComposition {
        /// Why the payload could not be wrapped.
        cause: UserDataCompositionCause,
        /// Explanation of the refusal, including any cloud-init header detail.
        detail: String,
    },
    /// The sync configuration refused the access preparation.
    #[error(transparent)]
    InvalidConfig(#[from] crate::sync::SyncError),
    /// The configured SSH identity file is missing or unreadable.
    #[error("cannot read SSH identity file `{path}`: {message}")]
    IdentityFile {
        /// Path that was checked, after `~/` expansion.
        path: String,
        /// Why the file could not be read.
        message: String,
    },
    /// The pre-allocation gate refused the configured access mode.
    #[error("{0}")]
    Refused(#[from] SshAccessRefusal),
    /// The ephemeral key's temporary directory could not be removed.
    #[error("failed to remove the ephemeral SSH key directory: {message}")]
    Cleanup {
        /// Underlying filesystem failure.
        message: String,
    },
}

impl SshAccessError {
    /// Returns the structured cause when the error carries one.
    ///
    /// Composition failures and gate refusals expose their domain cause here
    /// so the presentation layer can render the operator remedy without
    /// matching on detail text.
    #[must_use]
    pub const fn cause(&self) -> Option<SshAccessCause> {
        match self {
            Self::UserDataComposition { cause, .. } => Some(SshAccessCause::UserData(*cause)),
            Self::Refused(refusal) => match refusal {
                SshAccessRefusal::NoProjectKeys => Some(SshAccessCause::NoProjectKeys),
                SshAccessRefusal::AccessUnconfirmed { cause, .. } => {
                    Some(SshAccessCause::AccessUnconfirmed(*cause))
                }
            },
            _ => None,
        }
    }
}

/// Structured cause of an SSH access error that needs operator guidance.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SshAccessCause {
    /// The provider confirmed the project has no enabled key.
    NoProjectKeys,
    /// The listing could not be confirmed for `cause`.
    AccessUnconfirmed(ProjectKeyUnknownCause),
    /// The configured user-data could not be combined with the key script.
    UserData(UserDataCompositionCause),
}

/// Classifies a project-key status into the refusal vocabulary.
///
/// `Present` returns `Ok(())`; `Empty` becomes `NoProjectKeys`; `Unknown`
/// becomes `AccessUnconfirmed` carrying the cause and detail.
///
/// # Errors
///
/// Returns [`SshAccessRefusal::NoProjectKeys`] for a confirmed empty listing
/// and [`SshAccessRefusal::AccessUnconfirmed`] for an unconfirmed state.
///
/// # Examples
///
/// ```
/// use mriya::{
///     backend::{ProjectKeyStatus, ProjectKeyUnknownCause},
///     ssh_access::classify_project_key_status,
/// };
///
/// assert!(classify_project_key_status(ProjectKeyStatus::Present { count: 1 }).is_ok());
/// assert_eq!(
///     classify_project_key_status(ProjectKeyStatus::Empty),
///     Err(mriya::ssh_access::SshAccessRefusal::NoProjectKeys)
/// );
/// let unconfirmed = classify_project_key_status(ProjectKeyStatus::Unknown {
///     cause: ProjectKeyUnknownCause::Forbidden,
///     detail: String::from("HTTP 403"),
/// });
/// assert!(matches!(
///     unconfirmed,
///     Err(mriya::ssh_access::SshAccessRefusal::AccessUnconfirmed { .. })
/// ));
/// ```
pub fn classify_project_key_status(status: ProjectKeyStatus) -> Result<(), SshAccessRefusal> {
    match status {
        ProjectKeyStatus::Present { .. } => Ok(()),
        ProjectKeyStatus::Empty => Err(SshAccessRefusal::NoProjectKeys),
        ProjectKeyStatus::Unknown { cause, detail } => {
            Err(SshAccessRefusal::AccessUnconfirmed { cause, detail })
        }
    }
}
