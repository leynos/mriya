//! Atomic manifest persistence and the values that identify a run.
//!
//! The writer is deliberately separate from the document types: a reader can
//! reason about the schema without reading filesystem code, and the atomic
//! write has one obvious owner.

use std::io::Write as _;

use camino::{Utf8Path, Utf8PathBuf};
use time::{OffsetDateTime, format_description::well_known::Rfc3339};
use uuid::Uuid;

use super::{ProvenanceError, RunManifest};

/// Writes a manifest atomically with owner-only permissions.
#[derive(Clone, Debug)]
pub struct ManifestWriter {
    /// Destination path.
    path: Utf8PathBuf,
}

impl ManifestWriter {
    /// Creates a writer for `path`.
    #[must_use]
    pub fn new(path: impl Into<Utf8PathBuf>) -> Self { Self { path: path.into() } }

    /// Returns the destination path.
    #[must_use]
    pub fn path(&self) -> &Utf8Path { &self.path }

    /// Writes `manifest` through a synced temporary file and an atomic rename.
    ///
    /// The temporary file is created in the destination directory, so the
    /// rename cannot cross a filesystem boundary. Its permissions are set to
    /// owner-only before any content is written. The parent directory must
    /// already exist.
    ///
    /// # Errors
    ///
    /// Returns [`ProvenanceError::Manifest`] when the destination directory
    /// cannot be opened, the document cannot be serialized, or the write,
    /// sync, or rename fails.
    pub fn write(&self, manifest: &RunManifest) -> Result<(), ProvenanceError> {
        let parent = self
            .path
            .parent()
            .filter(|path| !path.as_str().is_empty())
            .unwrap_or_else(|| Utf8Path::new("."));
        let file_name = self
            .path
            .file_name()
            .ok_or_else(|| ProvenanceError::Manifest {
                path: self.path.clone(),
                message: String::from("the destination has no file name"),
            })?;
        let directory =
            cap_std::fs_utf8::Dir::open_ambient_dir(parent, cap_std::ambient_authority()).map_err(
                |err| ProvenanceError::Manifest {
                    path: self.path.clone(),
                    message: format!("could not open {parent}: {err}"),
                },
            )?;

        let mut bytes =
            serde_json::to_vec_pretty(manifest).map_err(|err| ProvenanceError::Manifest {
                path: self.path.clone(),
                message: err.to_string(),
            })?;
        bytes.push(b'\n');

        let temporary_name = format!(".mriya-manifest-{}.tmp", Uuid::new_v4().simple());
        let mut temporary = create_owner_only(&directory, &temporary_name).map_err(|err| {
            ProvenanceError::Manifest {
                path: self.path.clone(),
                message: format!("could not create a temporary file: {err}"),
            }
        })?;
        if let Err(err) = temporary
            .write_all(&bytes)
            .and_then(|()| temporary.sync_all())
        {
            drop(temporary);
            directory.remove_file(&temporary_name).ok();
            return Err(ProvenanceError::Manifest {
                path: self.path.clone(),
                message: err.to_string(),
            });
        }
        drop(temporary);

        directory
            .rename(&temporary_name, &directory, file_name)
            .map_err(|err| {
                directory.remove_file(&temporary_name).ok();
                ProvenanceError::Manifest {
                    path: self.path.clone(),
                    message: err.to_string(),
                }
            })?;
        // The rename is atomic, but the new directory entry is only durable
        // once the directory itself is synced. A platform that cannot sync a
        // directory still returns success here; the write is complete on
        // every platform and crash durability is best effort where unsupported.
        sync_directory(&directory);
        Ok(())
    }
}

/// Creates `name` exclusively with owner-only permissions on Unix.
#[cfg(unix)]
fn create_owner_only(
    directory: &cap_std::fs_utf8::Dir,
    name: &str,
) -> std::io::Result<cap_std::fs_utf8::File> {
    use cap_std::fs::OpenOptionsExt as _;

    let mut options = cap_std::fs::OpenOptions::new();
    options.write(true).create_new(true).mode(0o600);
    directory.open_with(name, &options)
}

/// Creates `name` with the platform's default permissions off Unix.
///
/// Windows has no Unix mode bits; the file is created inside the caller's
/// private staging directory and the platform ACL governs access. The
/// owner-only guarantee documented for Unix does not apply there.
#[cfg(not(unix))]
fn create_owner_only(
    directory: &cap_std::fs_utf8::Dir,
    name: &str,
) -> std::io::Result<cap_std::fs_utf8::File> {
    directory.create(name)
}

/// Returns the current time as an RFC 3339 timestamp.
///
/// # Examples
///
/// ```
/// use mriya::provenance::now_rfc3339;
///
/// let timestamp = now_rfc3339();
/// assert!(timestamp.contains('T'), "{timestamp}");
/// ```
#[must_use]
pub fn now_rfc3339() -> String {
    let now = OffsetDateTime::now_utc();
    now.format(&Rfc3339)
        .unwrap_or_else(|_| format!("unix:{}", now.unix_timestamp()))
}

/// Generates an identifier for one run.
///
/// The identifier appears both in the manifest and in the provider tag that
/// lets the janitor find an abandoned instance.
///
/// # Examples
///
/// ```
/// use mriya::provenance::run_id;
///
/// let first = run_id();
/// let second = run_id();
/// assert_ne!(first, second);
/// ```
#[must_use]
pub fn run_id() -> String { SYSTEM_RUN_IDS.next_run_id() }

/// Supplies fresh identifiers for runs.
///
/// The identifier appears in the manifest and in the provider tag the janitor
/// matches, so it is created once before provisioning. Keeping generation
/// behind this source lets a test supply its own identifier rather than
/// asserting only that a random one is present.
pub trait RunIdSource {
    /// Returns a fresh identifier for one run.
    ///
    /// # Examples
    ///
    /// ```
    /// use mriya::provenance::{RunIdSource, SYSTEM_RUN_IDS};
    ///
    /// let first = SYSTEM_RUN_IDS.next_run_id();
    /// let second = SYSTEM_RUN_IDS.next_run_id();
    /// assert_ne!(first, second);
    /// ```
    fn next_run_id(&self) -> String;
}

/// Generates run identifiers from random UUID v4 values.
#[derive(Clone, Copy, Debug, Default)]
pub struct RandomRunIds;

impl RunIdSource for RandomRunIds {
    fn next_run_id(&self) -> String { Uuid::new_v4().simple().to_string() }
}

/// The process-wide random run identifier source.
pub static SYSTEM_RUN_IDS: RandomRunIds = RandomRunIds;

/// Flushes the directory entry after a rename, ignoring platforms without it.
#[cfg(unix)]
fn sync_directory(directory: &cap_std::fs_utf8::Dir) {
    // A directory is opened as a file handle to reach `fsync` on the entry.
    // The failure is deliberately ignored: the write itself has already
    // succeeded, and a platform that refuses to sync a directory is no worse
    // off than before the call.
    if let Ok(handle) = directory.open(".") {
        drop(handle.sync_all());
    }
}

/// Non-Unix platforms have no directory fsync.
#[cfg(not(unix))]
fn sync_directory(_directory: &cap_std::fs_utf8::Dir) {}
