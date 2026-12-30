//! Race-hook wiring for the filesystem collection double.
//!
//! These builders configure the guest mutations that the double applies after
//! the boundary check or digest, or while the digest is hashing. They live in
//! a sibling module so the main `FsRunner` definition stays within the
//! repository's file-length limit.

use camino::Utf8PathBuf;

use super::double::FsRunner;

impl FsRunner {
    /// Replaces `relative` with a symlink after the early boundary check.
    #[cfg(not(windows))]
    pub fn replace_with_symlink_after_precheck(&self, relative: &str, target: &str) {
        self.race.replace_after_precheck(relative, target);
    }

    /// Replaces `relative` with a symlink after the digest walk succeeds.
    #[cfg(not(windows))]
    pub fn replace_with_symlink_after_digest(&self, relative: &str, target: &str) {
        self.race.replace_after_digest(relative, target);
    }

    /// Replaces the configured workspace root `relative` with a symlink to
    /// `target` after the early boundary check succeeds.
    #[cfg(not(windows))]
    pub fn replace_workspace_root_after_precheck(&self, relative: &str, target: &str) {
        self.race.replace_root_after_precheck(relative, target);
    }

    /// Replaces the configured workspace root `relative` with a symlink to
    /// `target` after the digest walk succeeds.
    #[cfg(not(windows))]
    pub fn replace_workspace_root_after_digest(&self, relative: &str, target: &str) {
        self.race.replace_root_after_digest(relative, target);
    }

    /// Replaces the configured workspace root `relative` with another real
    /// directory holding `source` after the early boundary check succeeds.
    #[cfg(not(windows))]
    pub fn replace_workspace_root_with_directory_after_precheck(
        &self,
        relative: &str,
        source: &Utf8PathBuf,
        replacement_name: &str,
    ) {
        self.race
            .replace_root_with_directory_after_precheck(relative, source, replacement_name);
    }

    /// Replaces the configured workspace root `relative` with another real
    /// directory holding `source` after the digest walk succeeds.
    #[cfg(not(windows))]
    pub fn replace_workspace_root_with_directory_after_digest(
        &self,
        relative: &str,
        source: &Utf8PathBuf,
        replacement_name: &str,
    ) {
        self.race
            .replace_root_with_directory_after_digest(relative, source, replacement_name);
    }

    /// Replaces `relative` with a symlink to `target` while the digest command
    /// runs.
    #[cfg(not(windows))]
    pub fn replace_with_symlink_during_digest(&self, relative: &str, target: &str) {
        self.race.replace_during_digest(relative, target);
    }
}
