//! Guest digest command construction and staging cleanup.
//!
//! The guest produces one NUL-delimited SHA-256 listing per declared path via
//! GNU `sha256sum --zero`. Every collection run owns a unique guest directory
//! under `/tmp`, created exclusively before any listing is written and removed
//! after the run. A listing therefore cannot collide with a declared path,
//! even when the remote workspace is `/tmp` itself. The listing is fetched
//! into a hidden staging directory below the collection destination, read back
//! and parsed, and the staging directory is removed before the declared-path
//! transfer starts.

use std::time::Duration;

use camino::Utf8Path;
use cap_std::{ambient_authority, fs_utf8::Dir};
use shell_escape::unix::escape;
use uuid::Uuid;

use super::{CollectPath, spec::STAGING_DIRECTORY_NAME};

/// Returns a fresh guest directory path for one collection run.
///
/// The random suffix makes the path unguessable, so a declared path relative
/// to `/tmp` cannot resolve to a listing location.
pub(super) fn guest_directory() -> String {
    format!("/tmp/mriya-collect-{}", Uuid::new_v4().simple())
}

/// Builds the guest command that creates `directory` exclusively.
///
/// `mkdir` without `-p` fails when the path already exists, so a collision
/// cannot silently reuse another run's directory.
pub(super) fn setup_command(directory: &str) -> String {
    format!("mkdir -- {}", escape(directory.into()))
}

/// Builds the guest command that removes `directory` and its listings.
///
/// Cleanup is best-effort: the run has already produced its report, so a
/// failure to remove the temporary directory must not change the outcome.
pub(super) fn cleanup_command(directory: &str) -> String {
    format!("rm -rf -- {}", escape(directory.into()))
}

/// Returns the guest digest file path for the path at `index`.
pub(super) fn digest_file_path(directory: &str, index: usize) -> String {
    format!("{directory}/{index}.sha256")
}

/// Builds the guest command that writes the SHA-256 listing to `remote_digest`.
///
/// Both the target path and the redirect target are shell-escaped with
/// `shell_escape`, so a name containing spaces or quotes reaches `find` as one
/// literal operand and the redirect writes to one literal path.
pub(super) fn digest_command(path: &CollectPath, remote_digest: &str) -> String {
    let target = escape(format!("./{}", path.as_str()).into());
    let digest = escape(remote_digest.into());
    format!("find {target} -type f -exec sha256sum --zero -- {{}} + > {digest}")
}

/// Removes the staging directory, tolerating its absence.
pub(super) fn remove_staging(destination: &Utf8Path) -> std::io::Result<()> {
    let root = Dir::open_ambient_dir(destination, ambient_authority())?;
    match root.remove_dir_all(STAGING_DIRECTORY_NAME) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error),
    }
}

/// Converts a duration to nanoseconds, saturating at `u64::MAX`.
pub(super) fn elapsed_nanos(duration: Duration) -> u64 {
    u64::try_from(duration.as_nanos()).unwrap_or(u64::MAX)
}

#[cfg(test)]
mod tests {
    //! Command construction tests for the guest digest step.

    use super::{digest_command, digest_file_path, setup_command};
    use crate::collect::CollectPath;

    /// The digest redirect target is shell-escaped when it contains spaces.
    #[test]
    fn digest_command_escapes_the_redirect_target() {
        let path = CollectPath::parse("results dir").expect("valid path");

        let command = digest_command(&path, "/tmp/collect dir/0.sha256");

        assert!(
            command.ends_with("> '/tmp/collect dir/0.sha256'"),
            "the redirect target must be one quoted operand: {command}"
        );
    }

    /// A per-index path keeps the digest listings under the run directory.
    #[test]
    fn digest_paths_are_placed_under_the_run_directory() {
        assert_eq!(
            digest_file_path("/tmp/mriya-collect-abc", 2),
            "/tmp/mriya-collect-abc/2.sha256"
        );
    }

    /// The setup command refuses to reuse an existing directory.
    #[test]
    fn setup_command_uses_exclusive_mkdir() {
        assert_eq!(
            setup_command("/tmp/mriya-collect-abc"),
            "mkdir -- /tmp/mriya-collect-abc"
        );
    }
}
