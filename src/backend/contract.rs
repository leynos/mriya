//! Contract values shared by every backend implementation.
//!
//! The future alias keeps the object-safe trait signature short, and
//! [`ProjectKeyStatus`] is the three-state answer the pre-allocation SSH
//! access gate asks a backend for. Keeping them in their own module keeps
//! `backend/mod.rs` within the repository's file-size budget.

use std::{future::Future, pin::Pin};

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
/// use mriya::backend::ProjectKeyStatus;
///
/// assert_eq!(ProjectKeyStatus::Empty, ProjectKeyStatus::Empty);
/// let present = ProjectKeyStatus::Present { count: 2 };
/// assert_eq!(present, ProjectKeyStatus::Present { count: 2 });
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
    ///
    /// Causes include a forbidden listing, a transport or server error, a
    /// decoding error, or a backend that does not support the query.
    Unknown {
        /// Human-readable reason the state could not be established.
        reason: String,
    },
}

/// Future returned by backend operations.
pub type BackendFuture<'a, T, E> = Pin<Box<dyn Future<Output = Result<T, E>> + Send + 'a>>;
