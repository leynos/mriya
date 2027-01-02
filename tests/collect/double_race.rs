//! Race-hook wiring for the filesystem collection double.
//!
//! These builders configure the guest mutations that the double applies after
//! the boundary check or digest, or while the digest is hashing. They live in
//! a sibling module so the main `FsRunner` definition stays within the
//! repository's file-length limit.

use std::sync::PoisonError;

use camino::Utf8PathBuf;
use mriya::sync::CommandOutput;

use super::{double::FsRunner, guest_command::run_guest_command_with_prelude};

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

impl FsRunner {
    /// Prepends `prelude` to every digest command run in the guest shell.
    ///
    /// The prelude must shell-terminate itself, for example `ulimit -f 4; `,
    /// and lets a test constrain the guest during digest hashing.
    pub fn set_digest_prelude(&self, prelude: &str) {
        *self
            .digest_prelude
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = Some(prelude.to_owned());
    }

    /// Runs the configured digest prelude and the during-digest race hook, if
    /// either is set.
    pub(super) fn run_digest_with_prelude(&self, command: &str) -> Option<CommandOutput> {
        let configured = self
            .digest_prelude
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        let race_script = match (
            self.race.during_digest_target(),
            self.race.during_digest_symlink_target(),
        ) {
            (Some(relative), Some(target)) => Some(super::digest_probe::build_during_digest_probe(
                &self.guest_root,
                &self.workspace_root,
                &relative,
                &target,
            )),
            _ => None,
        };
        let prelude = match (configured, race_script) {
            (Some(prefix), Some(race)) => format!("{prefix}{race}"),
            (Some(prefix), None) => prefix,
            (None, Some(script)) => script,
            (None, None) => return None,
        };
        Some(run_guest_command_with_prelude(
            &self.command_context(),
            command,
            &prelude,
        ))
    }
}
