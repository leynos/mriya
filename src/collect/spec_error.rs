//! Errors raised while building a collection request.
//!
//! Kept apart from the validation logic so the failure vocabulary is
//! reviewable in one place and the specification module stays within the
//! repository's file-size budget.

use camino::Utf8PathBuf;
use thiserror::Error;

/// Errors raised while building a [`crate::collect::CollectionRequest`].
#[derive(Clone, Debug, Eq, Error, PartialEq)]
pub enum CollectSpecError {
    /// The path was empty after normalization.
    #[error("collection path must not be empty")]
    EmptyPath,
    /// The path began with `/`.
    #[error("collection path `{path}` must be relative to the remote workspace")]
    AbsolutePath {
        /// The rejected path as supplied.
        path: String,
    },
    /// The path contained a parent-directory component.
    #[error("collection path `{path}` must not contain `..`")]
    ParentComponent {
        /// The rejected path as supplied.
        path: String,
    },
    /// The path contained an empty or current-directory component.
    #[error("collection path `{path}` contains an invalid component")]
    InvalidComponent {
        /// The rejected path as supplied.
        path: String,
    },
    /// The path contained an ASCII control character.
    #[error("collection path `{path}` must not contain ASCII control characters")]
    ControlCharacter {
        /// The rejected path as supplied.
        path: String,
    },
    /// The path contained a backslash.
    ///
    /// The remote rsync is passed the path with `--secluded-args`, which
    /// treats a backslash as an escape character; a literal backslash cannot
    /// be addressed unambiguously. Collection therefore refuses it rather
    /// than transferring a different entry.
    #[error("collection path `{path}` must not contain a backslash")]
    Backslash {
        /// The rejected path as supplied.
        path: String,
    },
    /// The normalized path began with `-`.
    #[error("collection path `{path}` must not begin with `-`")]
    LeadingDash {
        /// The rejected path as supplied.
        path: String,
    },
    /// The first component is reserved for Mriya's own files.
    #[error("collection path `{path}` uses the reserved name `{name}` as its first component")]
    ReservedName {
        /// The rejected path as supplied.
        path: String,
        /// The reserved component that was found.
        name: String,
    },
    /// Two declared paths are identical.
    #[error("collection path `{path}` is declared more than once")]
    Duplicate {
        /// The duplicated normalized path.
        path: String,
    },
    /// One declared path lies inside another.
    #[error("collection path `{inner}` is nested inside `{outer}`")]
    Nested {
        /// The enclosing path.
        outer: String,
        /// The path inside `outer`.
        inner: String,
    },
    /// A filesystem operation on the destination failed.
    #[error("failed to prepare collection destination `{path}`: {message}")]
    DestinationIo {
        /// The destination path being prepared.
        path: Utf8PathBuf,
        /// Underlying error text.
        message: String,
    },
    /// The destination already exists and holds entries.
    #[error("collection destination `{path}` must be empty or absent")]
    DestinationNotEmpty {
        /// The non-empty destination path.
        path: Utf8PathBuf,
    },
    /// The current working directory could not be read as UTF-8 while
    /// resolving a relative destination.
    #[error("cannot resolve a relative collection destination: {message}")]
    WorkingDirectory {
        /// Underlying error text.
        message: String,
    },
}
