//! The source facts exported to the remote shell.
//!
//! `.git` is never transferred, so a build script on the guest cannot ask Git
//! which commit it is building. Three environment variables carry the answer:
//!
//! - `MRIYA_SOURCE_COMMIT` is the resolved commit, or empty when the source is not a Git working
//!   tree.
//! - `MRIYA_SOURCE_DIRTY` is `true`, `false`, or `unknown` when Git facts could not be read.
//! - `MRIYA_SOURCE_DIGEST` is the canonical digest of the staged tree.
//!
//! The values describe the staged copy, not a later edit to the working tree.

use shell_escape::unix::escape;

use super::{SourceIdentity, SourceInput};

/// Source facts exported into a remote command's shell.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SourceEnvironment {
    /// Commit the source resolved to, when it is a Git source.
    pub commit: Option<String>,
    /// Dirty state, or `None` when Git facts could not be read.
    pub dirty: Option<bool>,
    /// Canonical digest of the staged tree.
    pub tree_digest: String,
}

impl SourceEnvironment {
    /// Builds the exports from a staged source's identity.
    ///
    /// A source materialized from a committed ref has no working tree to
    /// inspect, so its dirty state is `false` rather than unknown.
    ///
    /// # Examples
    ///
    /// ```
    /// use mriya::provenance::{SourceEnvironment, SourceIdentity, SourceInput};
    ///
    /// let identity = SourceIdentity {
    ///     arm: None,
    ///     input: SourceInput::Ref {
    ///         repository: String::from("/repo"),
    ///         reference: String::from("HEAD"),
    ///         commit: String::from("abc123"),
    ///     },
    ///     commit: Some(String::from("abc123")),
    ///     tree_digest: String::from("sha256:00"),
    ///     file_count: 0,
    ///     total_bytes: 0,
    ///     pinned_inputs: Vec::new(),
    ///     git: None,
    ///     git_unavailable_reason: Some(String::from("committed ref")),
    /// };
    /// let environment = SourceEnvironment::from_identity(&identity);
    /// assert_eq!(environment.commit.as_deref(), Some("abc123"));
    /// assert_eq!(environment.dirty, Some(false));
    /// ```
    #[must_use]
    pub fn from_identity(identity: &SourceIdentity) -> Self {
        let dirty = match (&identity.input, &identity.git) {
            (_, Some(git)) => Some(git.dirty),
            (SourceInput::Ref { .. }, None) => Some(false),
            (SourceInput::WorkingTree { .. }, None) => None,
        };
        Self {
            commit: identity.commit.clone(),
            dirty,
            tree_digest: identity.tree_digest.clone(),
        }
    }

    /// Renders the three exports for a remote shell command.
    ///
    /// Every value is shell-escaped. All three variables are always exported,
    /// so a build script can test for emptiness rather than for a missing
    /// variable.
    #[must_use]
    pub fn exports(&self) -> String {
        let commit = self.commit.as_deref().unwrap_or_default();
        let dirty = match self.dirty {
            Some(true) => "true",
            Some(false) => "false",
            None => "unknown",
        };
        format!(
            "export MRIYA_SOURCE_COMMIT={commit}; export MRIYA_SOURCE_DIRTY={dirty}; \
             export MRIYA_SOURCE_DIGEST={digest}; ",
            commit = escape(commit.into()),
            digest = escape(self.tree_digest.as_str().into()),
        )
    }
}
#[cfg(test)]
mod tests {
    //! Export rendering.

    use super::{SourceEnvironment, SourceIdentity, SourceInput};

    fn identity(input: SourceInput, commit: Option<&str>, dirty: Option<bool>) -> SourceIdentity {
        SourceIdentity {
            arm: None,
            input,
            commit: commit.map(str::to_owned),
            tree_digest: String::from("sha256:abc"),
            file_count: 1,
            total_bytes: 4,
            pinned_inputs: Vec::new(),
            git: dirty.map(|is_dirty| super::super::GitIdentity {
                commit: String::from("abc123"),
                dirty: is_dirty,
                dirty_paths: Vec::new(),
                dirty_count: 0,
                repository_root: String::from("."),
            }),
            git_unavailable_reason: None,
        }
    }

    #[test]
    fn all_three_values_are_exported() {
        let environment = SourceEnvironment::from_identity(&identity(
            SourceInput::WorkingTree {
                path: String::from("."),
            },
            Some("abc123"),
            Some(true),
        ));

        let exports = environment.exports();

        assert!(exports.contains("MRIYA_SOURCE_COMMIT=abc123"));
        assert!(exports.contains("MRIYA_SOURCE_DIRTY=true"));
        assert!(exports.contains("sha256:abc"), "{exports}");
    }

    #[test]
    fn an_unreadable_working_tree_reports_unknown_dirty_state() {
        let environment = SourceEnvironment::from_identity(&identity(
            SourceInput::WorkingTree {
                path: String::from("."),
            },
            None,
            None,
        ));

        let exports = environment.exports();

        assert!(exports.contains("MRIYA_SOURCE_COMMIT=''"));
        assert!(exports.contains("MRIYA_SOURCE_DIRTY=unknown"));
    }

    #[test]
    fn a_committed_ref_is_never_reported_dirty() {
        let environment = SourceEnvironment::from_identity(&identity(
            SourceInput::Ref {
                repository: String::from("/repo"),
                reference: String::from("HEAD"),
                commit: String::from("abc123"),
            },
            Some("abc123"),
            None,
        ));

        assert_eq!(environment.dirty, Some(false));
    }
}
