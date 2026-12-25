//! The ephemeral SSH key guard.
//!
//! [`EphemeralKey`] owns one generated Ed25519 key pair for the lifetime of a
//! workflow. The private key lives in a private temporary directory under the
//! system temporary directory, never inside the synchronized workspace, and is
//! removed when the guard is closed or dropped. The public key line carries a
//! random comment so two invocations cannot be confused in an
//! `authorized_keys` file.

use std::{fmt, io::Write as _};

use camino::Utf8PathBuf;
#[cfg(unix)]
use cap_std::fs::{Permissions, PermissionsExt as _};
use cap_std::{
    ambient_authority,
    fs_utf8::{Dir, OpenOptions},
};
use ssh_key::{HashAlg, LineEnding, PrivateKey, private::Ed25519Keypair};
use tempfile::TempDir;

use super::SshAccessError;

/// Size of an Ed25519 seed in bytes.
const ED25519_SEED_LEN: usize = 32;
/// File name of the private key inside the guard's directory.
const PRIVATE_KEY_FILE: &str = "id_ed25519";
/// Unix mode of the guard's temporary directory.
#[cfg(unix)]
const DIRECTORY_MODE: u32 = 0o700;
/// Unix mode of the private key file.
#[cfg(unix)]
const PRIVATE_KEY_MODE: u32 = 0o600;

/// A generated ephemeral SSH key pair with its private directory.
///
/// The guard owns the temporary directory. Dropping it removes the directory,
/// and [`EphemeralKey::close`] removes it explicitly and reports a failure.
///
/// # Examples
///
/// ```no_run
/// use mriya::ssh_access::EphemeralKey;
///
/// let key = EphemeralKey::generate("mriya-ephemeral-abc123")?;
/// let path = key.private_key_path().to_path_buf();
/// assert!(path.exists());
/// key.close()?;
/// assert!(!path.exists());
/// # Ok::<(), mriya::ssh_access::SshAccessError>(())
/// ```
pub struct EphemeralKey {
    /// Temporary directory holding the private key.
    directory: TempDir,
    /// Path to the private key, inside `directory`.
    private_key_path: Utf8PathBuf,
    /// OpenSSH `authorized_keys` line for the public key.
    authorized_key: String,
    /// SHA-256 fingerprint of the public key.
    fingerprint: String,
}

impl EphemeralKey {
    /// Generates an Ed25519 key pair and writes its private key to a new
    /// private temporary directory.
    ///
    /// `comment` is recorded on the public key and appears in the
    /// `authorized_keys` line, so the operator can identify which invocation
    /// installed it.
    ///
    /// # Errors
    ///
    /// Returns [`SshAccessError::KeyGeneration`] when the operating system's
    /// random source fails, [`SshAccessError::KeyEncoding`] when the key cannot
    /// be encoded, and the temporary-directory or key-write variants when the
    /// filesystem refuses the operation.
    ///
    /// For example, a guard built with comment `mriya-ephemeral-1234` writes a
    /// private key whose path ends in `id_ed25519` and exposes a public key
    /// line carrying that comment.
    pub fn generate(comment: &str) -> Result<Self, SshAccessError> {
        let mut seed = [0_u8; ED25519_SEED_LEN];
        ssh_key::getrandom::fill(&mut seed).map_err(|err| SshAccessError::KeyGeneration {
            message: err.to_string(),
        })?;
        let keypair = Ed25519Keypair::from_seed(&seed);
        let private_key = PrivateKey::new(keypair.into(), comment).map_err(|err| {
            SshAccessError::KeyEncoding {
                message: err.to_string(),
            }
        })?;
        let pem =
            private_key
                .to_openssh(LineEnding::LF)
                .map_err(|err| SshAccessError::KeyEncoding {
                    message: err.to_string(),
                })?;
        let authorized_key =
            private_key
                .public_key()
                .to_openssh()
                .map_err(|err| SshAccessError::KeyEncoding {
                    message: err.to_string(),
                })?;
        let fingerprint = private_key
            .public_key()
            .fingerprint(HashAlg::Sha256)
            .to_string();

        let directory = create_private_directory()?;
        let root = Utf8PathBuf::from_path_buf(directory.path().to_path_buf()).map_err(|path| {
            SshAccessError::TempDirectory {
                message: format!("the temporary directory is not UTF-8: {}", path.display()),
            }
        })?;
        write_private_key(&root, pem.as_bytes())?;
        let private_key_path = root.join(PRIVATE_KEY_FILE);

        Ok(Self {
            directory,
            private_key_path,
            authorized_key,
            fingerprint,
        })
    }

    /// Returns the path to the private key.
    ///
    /// For example, the path is inside the system temporary directory and
    /// names the file `id_ed25519`.
    #[must_use]
    pub const fn private_key_path(&self) -> &Utf8PathBuf { &self.private_key_path }

    /// Returns the `authorized_keys` line for the public key.
    ///
    /// For example, the line starts with `ssh-ed25519 ` and ends with the
    /// comment the guard was generated with.
    #[must_use]
    pub fn authorized_key(&self) -> &str { &self.authorized_key }

    /// Returns the SHA-256 fingerprint of the public key.
    #[must_use]
    pub fn fingerprint(&self) -> &str { &self.fingerprint }

    /// Removes the temporary directory and everything in it.
    ///
    /// Prefer this over relying on [`Drop`] so a removal failure is reported
    /// and the operator can delete the key by hand.
    ///
    /// # Errors
    ///
    /// Returns [`SshAccessError::Cleanup`] when the directory cannot be
    /// removed.
    pub fn close(self) -> Result<(), SshAccessError> {
        self.directory
            .close()
            .map_err(|err| SshAccessError::Cleanup {
                message: err.to_string(),
            })
    }
}

impl fmt::Debug for EphemeralKey {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        // The private key path and fingerprint identify the key; the key
        // material itself must never reach a log line.
        formatter
            .debug_struct("EphemeralKey")
            .field("private_key_path", &self.private_key_path)
            .field("fingerprint", &self.fingerprint)
            .finish_non_exhaustive()
    }
}

/// Creates a temporary directory only the current user can enter.
///
/// `tempfile` creates temporary directories with the process default mode, so
/// the mode is narrowed to `0700` before the directory is returned. The
/// directory is still empty at that point: the private key is written only
/// after this function succeeds, so the key never exists in a wider directory.
///
/// # Errors
///
/// Returns [`SshAccessError::TempDirectory`] when the directory cannot be
/// created or its permissions cannot be restricted.
fn create_private_directory() -> Result<TempDir, SshAccessError> {
    let mut builder = tempfile::Builder::new();
    builder.prefix("mriya-ssh-key-");
    let directory = builder
        .tempdir()
        .map_err(|err| SshAccessError::TempDirectory {
            message: err.to_string(),
        })?;
    #[cfg(unix)]
    restrict_directory_permissions(&directory)?;
    Ok(directory)
}

/// Narrows `directory` to owner-only access.
///
/// # Errors
///
/// Returns [`SshAccessError::TempDirectory`] when the directory cannot be
/// opened or its mode updated.
#[cfg(unix)]
fn restrict_directory_permissions(directory: &TempDir) -> Result<(), SshAccessError> {
    let cap_dir = cap_std::fs::Dir::open_ambient_dir(directory.path(), ambient_authority())
        .map_err(|err| SshAccessError::TempDirectory {
            message: err.to_string(),
        })?;
    cap_dir
        .set_permissions(".", Permissions::from_mode(DIRECTORY_MODE))
        .map_err(|err| SshAccessError::TempDirectory {
            message: format!("cannot restrict directory permissions: {err}"),
        })
}

/// Writes `contents` as `id_ed25519` in `root`, with mode `0600` on Unix.
///
/// # Errors
///
/// Returns [`SshAccessError::KeyWrite`] when the file cannot be created or
/// written, and [`SshAccessError::KeyPermissions`] when its mode cannot be
/// restricted on Unix.
fn write_private_key(root: &Utf8PathBuf, contents: &[u8]) -> Result<(), SshAccessError> {
    let dir = Dir::open_ambient_dir(root, ambient_authority()).map_err(|err| {
        SshAccessError::KeyWrite {
            message: err.to_string(),
        }
    })?;
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use cap_std::fs::OpenOptionsExt as _;
        options.mode(PRIVATE_KEY_MODE);
    }
    let mut file =
        dir.open_with(PRIVATE_KEY_FILE, &options)
            .map_err(|err| SshAccessError::KeyWrite {
                message: err.to_string(),
            })?;
    file.write_all(contents)
        .map_err(|err| SshAccessError::KeyWrite {
            message: err.to_string(),
        })?;
    // `open_with`'s mode is subject to the process umask, so the mode is set
    // explicitly afterwards to guarantee 0600 whatever the umask is.
    #[cfg(unix)]
    dir.set_permissions(PRIVATE_KEY_FILE, Permissions::from_mode(PRIVATE_KEY_MODE))
        .map_err(|err| SshAccessError::KeyPermissions {
            message: err.to_string(),
        })?;
    Ok(())
}

#[cfg(test)]
mod tests {
    //! Unit tests for the ephemeral key guard.

    use ssh_key::AuthorizedKeys;

    use super::*;

    /// The private key and directory have owner-only modes on Unix.
    #[cfg(unix)]
    #[test]
    fn the_private_key_and_directory_have_owner_only_modes() {
        use cap_std::fs::PermissionsExt as _;

        let key = EphemeralKey::generate("mriya-ephemeral-test").expect("key generation succeeds");
        let parent = key
            .private_key_path()
            .parent()
            .expect("private key has a parent");
        let dir = Dir::open_ambient_dir(parent, ambient_authority()).expect("open key directory");
        let file_mode = dir
            .metadata(PRIVATE_KEY_FILE)
            .expect("private key metadata")
            .permissions()
            .mode()
            & 0o777;
        let dir_mode = dir
            .dir_metadata()
            .expect("directory metadata")
            .permissions()
            .mode()
            & 0o777;

        assert_eq!(file_mode, 0o600, "private key must be mode 0600");
        assert_eq!(dir_mode, 0o700, "temporary directory must be mode 0700");
    }

    /// Closing the guard removes its directory.
    #[test]
    fn close_removes_the_private_directory() {
        let key = EphemeralKey::generate("mriya-ephemeral-test").expect("key generation succeeds");
        let directory = key
            .private_key_path()
            .parent()
            .expect("private key has a parent")
            .to_path_buf();

        key.close().expect("close removes the directory");

        assert!(!directory.exists(), "the directory must be removed");
    }

    /// Dropping the guard removes its directory.
    #[test]
    fn drop_removes_the_private_directory() {
        let directory = {
            let key =
                EphemeralKey::generate("mriya-ephemeral-test").expect("key generation succeeds");
            key.private_key_path()
                .parent()
                .expect("private key has a parent")
                .to_path_buf()
        };

        assert!(!directory.exists(), "drop must remove the directory");
    }

    /// The public key line parses as one Ed25519 entry with the comment.
    #[test]
    fn the_authorized_key_round_trips_through_the_parser() {
        let key =
            EphemeralKey::generate("mriya-ephemeral-abc123").expect("key generation succeeds");

        let parsed: Vec<_> = AuthorizedKeys::new(key.authorized_key())
            .collect::<Result<_, _>>()
            .expect("the public key line must parse");

        assert_eq!(parsed.len(), 1, "exactly one key must be present");
        let entry = parsed
            .first()
            .expect("the parser yielded one key, so the first exists");
        assert_eq!(
            entry.public_key().comment().as_str_lossy(),
            "mriya-ephemeral-abc123"
        );
        assert_eq!(
            entry.public_key().algorithm().as_str(),
            "ssh-ed25519",
            "the key must be Ed25519"
        );
    }

    /// The private key on disk is an unencrypted OpenSSH key matching the
    /// public line.
    #[test]
    fn the_private_key_file_matches_the_authorized_key() {
        let key = EphemeralKey::generate("mriya-ephemeral-test").expect("key generation succeeds");
        let parent = key
            .private_key_path()
            .parent()
            .expect("private key has a parent");
        let dir = Dir::open_ambient_dir(parent, ambient_authority()).expect("open key directory");
        let pem = dir
            .read_to_string(PRIVATE_KEY_FILE)
            .expect("private key reads");

        let private = PrivateKey::from_openssh(pem.as_bytes()).expect("private key parses");

        assert_eq!(
            private
                .public_key()
                .to_openssh()
                .expect("public key encodes"),
            key.authorized_key()
        );
    }

    /// The `Debug` output names the path and fingerprint and never the PEM.
    #[test]
    fn debug_output_is_redacted() {
        let key = EphemeralKey::generate("mriya-ephemeral-test").expect("key generation succeeds");
        let rendered = format!("{key:?}");

        assert!(
            rendered.contains(key.private_key_path().as_str()),
            "the path must be shown: {rendered}"
        );
        assert!(
            rendered.contains(key.fingerprint()),
            "the fingerprint must be shown: {rendered}"
        );
        assert!(
            !rendered.contains("BEGIN OPENSSH PRIVATE KEY"),
            "the private key must never be shown: {rendered}"
        );
        assert!(
            !rendered.contains(key.authorized_key()),
            "the public key line is not needed in Debug output: {rendered}"
        );
    }
}
