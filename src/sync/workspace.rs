//! A domain-neutral reference to the workspace to synchronize.
//!
//! The run domain passes the workspace through its phases without naming a
//! filesystem path type. The sync adapter owns the path representation and
//! converts the reference back to a path only at the transfer edge.

use camino::{Utf8Path, Utf8PathBuf};

/// A borrowed reference to the local workspace a run synchronizes.
///
/// The run layer carries this reference through its phases; only the sync
/// adapter resolves it to a concrete path when it builds the transfer.
///
/// # Examples
///
/// ```
/// use camino::Utf8Path;
/// use mriya::sync::WorkspaceSource;
///
/// let source = WorkspaceSource::new(Utf8Path::new("/work/project"));
/// assert_eq!(source.as_path(), Utf8Path::new("/work/project"));
/// ```
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct WorkspaceSource<'a> {
    /// The workspace path, owned by the sync adapter's boundary.
    path: &'a Utf8Path,
}

impl<'a> WorkspaceSource<'a> {
    /// Wraps a workspace path as a domain-neutral reference.
    #[must_use]
    pub const fn new(path: &'a Utf8Path) -> Self { Self { path } }

    /// Returns the underlying workspace path for the sync adapter.
    #[must_use]
    pub const fn as_path(&self) -> &'a Utf8Path { self.path }
}

impl<'a> From<&'a Utf8Path> for WorkspaceSource<'a> {
    fn from(path: &'a Utf8Path) -> Self { Self::new(path) }
}

impl<'a> From<&'a Utf8PathBuf> for WorkspaceSource<'a> {
    fn from(path: &'a Utf8PathBuf) -> Self { Self::new(path.as_path()) }
}
