//! Contract values shared by every backend implementation.
//!
//! The future alias keeps the object-safe trait signature short, and
//! [`ProjectKeyStatus`] is the three-state answer the pre-allocation SSH
//! access gate asks a backend for. Keeping them in their own module keeps
//! `backend/mod.rs` within the repository's file-size budget.

/// Why a backend could not establish the project's SSH-key state.
///
/// The cause is a domain value, so the gate and the presentation layer can
/// choose operator guidance without parsing adapter prose. Provider-specific
/// detail travels beside it in [`ProjectKeyStatus::Unknown`].
///
/// # Examples
///
/// ```
/// use mriya::backend::ProjectKeyUnknownCause;
///
/// assert_eq!(ProjectKeyUnknownCause::Forbidden.as_str(), "forbidden");
/// ```
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ProjectKeyUnknownCause {
    /// The provider refused the listing, for example with HTTP 401, 403 or a
    /// `permissions_denied` body.
    Forbidden,
    /// A transport, server or unexpected-status failure prevented the read.
    Unavailable,
    /// The provider returned a body that did not decode as the listing model.
    Undecodable,
    /// The pages contradicted each other or the agreed `total_count`.
    Inconsistent,
    /// The backend does not implement the query.
    Unsupported,
}

impl ProjectKeyUnknownCause {
    /// Returns the stable spelling of the cause.
    ///
    /// For example, [`ProjectKeyUnknownCause::Undecodable`] renders as
    /// `undecodable`.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Forbidden => "forbidden",
            Self::Unavailable => "unavailable",
            Self::Undecodable => "undecodable",
            Self::Inconsistent => "inconsistent",
            Self::Unsupported => "unsupported",
        }
    }
}

/// Whether the provider holds an enabled SSH key for the project.
///
/// The three states are deliberately distinct: a confirmed empty listing must
/// not be reported when the provider could not be read. `Present` proves only
/// that the provider holds at least one enabled key; it does not prove that
/// the key reaches a newly created instance, or that the local SSH client
/// holds the matching private key.
///
/// # Examples
///
/// ```
/// use mriya::backend::{ProjectKeyStatus, ProjectKeyUnknownCause};
///
/// assert_eq!(ProjectKeyStatus::Empty, ProjectKeyStatus::Empty);
/// let present = ProjectKeyStatus::Present { count: 2 };
/// assert_eq!(present, ProjectKeyStatus::Present { count: 2 });
/// let unknown = ProjectKeyStatus::Unknown {
///     cause: ProjectKeyUnknownCause::Forbidden,
///     detail: String::from("HTTP 403"),
/// };
/// assert_eq!(unknown.cause(), Some(ProjectKeyUnknownCause::Forbidden));
/// ```
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ProjectKeyStatus {
    /// The provider confirmed at least one enabled project key.
    Present {
        /// Number of enabled keys the provider reported.
        count: usize,
    },
    /// The provider confirmed zero enabled project keys across every page.
    Empty,
    /// The backend could not establish whether the project has an enabled key.
    Unknown {
        /// Domain cause the gate can act on without parsing text.
        cause: ProjectKeyUnknownCause,
        /// Provider detail or consistency failure that explains the cause.
        detail: String,
    },
}

impl ProjectKeyStatus {
    /// Returns the domain cause when the state could not be established.
    ///
    /// For example, `Present { count: 1 }` returns `None`, while an `Unknown`
    /// state returns its cause.
    #[must_use]
    pub const fn cause(&self) -> Option<ProjectKeyUnknownCause> {
        match self {
            Self::Unknown { cause, .. } => Some(*cause),
            Self::Present { .. } | Self::Empty => None,
        }
    }
}
