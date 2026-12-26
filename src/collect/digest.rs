//! Guest digest command construction and staging cleanup.
//!
//! The guest produces one NUL-delimited SHA-256 listing per declared path via
//! GNU `sha256sum --zero`. The listing is written to a per-index file in
//! `/tmp`, fetched into a hidden staging directory below the collection
//! destination, read back and parsed, and the staging directory is removed
//! before the declared-path transfer starts.

use std::time::Duration;

use cap_std::{ambient_authority, fs_utf8::Dir};
use shell_escape::unix::escape;

use super::{CollectPath, spec::STAGING_DIRECTORY_NAME};

/// Returns the guest digest file path for the path at `index`.
pub(super) fn digest_file_path(index: usize) -> String {
    format!("/tmp/mriya-collect-{index}.sha256")
}

/// Builds the guest command that writes the SHA-256 listing to `remote_digest`.
///
/// The path is shell-escaped with `shell_escape` so a name containing spaces
/// or quotes reaches `find` as one literal operand.
pub(super) fn digest_command(path: &CollectPath, remote_digest: &str) -> String {
    let target = escape(format!("./{}", path.as_str()).into());
    format!("find {target} -type f -exec sha256sum --zero -- {{}} + > {remote_digest}")
}

/// Removes the staging directory, tolerating its absence.
pub(super) fn remove_staging(destination: &camino::Utf8Path) -> std::io::Result<()> {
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
