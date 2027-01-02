//! Local readability check for a configured SSH identity file.
//!
//! A configured `ssh_identity_file` that does not exist or cannot be read
//! fails only after the instance is created and SSH is attempted, which wastes
//! a billable allocation. Checking it before allocation turns that failure into
//! an actionable local refusal. The path is expanded through the caller's
//! injected environment so `~/` resolves exactly as `ssh` itself resolves it.

use cap_std::{ambient_authority, fs::File};
use mockable::Env;

use super::SshAccessError;
use crate::sync::{SyncConfig, expand_tilde_with_home, home_from_env};

/// Checks that a configured `ssh_identity_file` exists and is a readable file.
///
/// No check runs when no identity file is configured. A leading `~/` is
/// expanded through `env`; an undecodable or absent `HOME` is reported against
/// the configured path.
///
/// # Errors
///
/// Returns [`SshAccessError::IdentityFile`] naming the expanded path and why it
/// could not be read.
///
/// # Examples
///
/// ```
/// use mriya::{ssh_access::check_identity_file, sync::SyncConfig};
///
/// let config = SyncConfig {
///     rsync_bin: String::from("rsync"),
///     ssh_bin: String::from("ssh"),
///     ssh_user: String::from("root"),
///     remote_path: String::from("/home/ubuntu/project"),
///     ssh_batch_mode: true,
///     ssh_strict_host_key_checking: false,
///     ssh_known_hosts_file: String::from("/dev/null"),
///     ssh_identity_file: None,
///     volume_mount_path: String::from("/mriya"),
///     route_build_caches: true,
///     create_cache_directories: true,
///     ssh_access: mriya::sync::SshAccessSetting::ProjectKey,
///     ssh_identities_only: false,
/// };
/// check_identity_file(&config, &mockable::DefaultEnv).expect("no identity file needs no check");
/// ```
pub fn check_identity_file(
    config: &SyncConfig,
    env: &(impl Env + ?Sized),
) -> Result<(), SshAccessError> {
    let Some(configured) = config.ssh_identity_file.as_deref() else {
        return Ok(());
    };

    let home = home_from_env(env, configured).map_err(|_| SshAccessError::IdentityFile {
        path: configured.to_owned(),
        message: String::from("HOME is set to a value that is not valid UTF-8"),
    })?;
    let expanded = expand_tilde_with_home(configured, home.as_deref());

    let file = File::open_ambient(expanded.as_str(), ambient_authority()).map_err(|error| {
        SshAccessError::IdentityFile {
            path: expanded.clone(),
            message: error.to_string(),
        }
    })?;
    let is_file = file
        .metadata()
        .map(|metadata| metadata.is_file())
        .map_err(|error| SshAccessError::IdentityFile {
            path: expanded.clone(),
            message: error.to_string(),
        })?;

    if is_file {
        Ok(())
    } else {
        Err(SshAccessError::IdentityFile {
            path: expanded,
            message: String::from("the path is not a regular file"),
        })
    }
}

#[cfg(test)]
mod tests {
    //! Unit tests for the identity-file readability check.

    use std::env::VarError;

    use cap_std::fs_utf8::Dir;
    use mockable::MockEnv;
    use tempfile::TempDir;

    use super::*;
    use crate::test_helpers::mock_env;

    /// Builds a base configuration with the given identity file.
    fn config_with_identity(identity: Option<String>) -> SyncConfig {
        SyncConfig {
            rsync_bin: String::from("rsync"),
            ssh_bin: String::from("ssh"),
            ssh_user: String::from("ubuntu"),
            remote_path: String::from("/remote"),
            ssh_batch_mode: true,
            ssh_strict_host_key_checking: false,
            ssh_known_hosts_file: String::from("/dev/null"),
            ssh_identity_file: identity,
            volume_mount_path: String::from("/mriya"),
            route_build_caches: true,
            create_cache_directories: true,
            ssh_access: crate::sync::SshAccessSetting::ProjectKey,
            ssh_identities_only: false,
        }
    }

    /// No configuration means nothing to check.
    #[test]
    fn no_identity_file_is_accepted() {
        let config = config_with_identity(None);

        check_identity_file(&config, &mock_env(&[])).expect("an absent identity needs no check");
    }

    /// A readable file passes.
    #[test]
    fn a_readable_file_is_accepted() {
        let temp = TempDir::new().expect("temp dir");
        let root = camino::Utf8Path::from_path(temp.path()).expect("utf8 temp path");
        let dir = Dir::open_ambient_dir(root, ambient_authority()).expect("open temp dir");
        dir.write("id_ed25519", "key").expect("fixture write");
        let path = root.join("id_ed25519");
        let config = config_with_identity(Some(path.into_string()));

        check_identity_file(&config, &mock_env(&[])).expect("a readable file must pass");
    }

    /// A missing file is refused with a domain error naming the path; the
    /// presentation layer adds the operator remedy.
    #[test]
    fn a_missing_file_is_refused_naming_the_path() {
        let temp = TempDir::new().expect("temp dir");
        let path = temp.path().join("missing_ed25519");
        let config = config_with_identity(Some(path.to_string_lossy().into_owned()));

        let error = check_identity_file(&config, &mock_env(&[]))
            .expect_err("a missing identity file must be refused");
        let message = error.to_string();

        assert!(message.contains("missing_ed25519"), "{message}");
        assert!(
            !message.contains("MRIYA_SYNC_SSH_ACCESS"),
            "the domain error must not carry the operator remedy: {message}"
        );
        let rendered = crate::presentation::ssh_access::render_ssh_access_error(&error);
        assert!(
            rendered.contains("MRIYA_SYNC_SSH_ACCESS=ephemeral"),
            "{rendered}"
        );
    }

    /// A directory is refused as not a regular file.
    #[test]
    fn a_directory_is_refused() {
        let temp = TempDir::new().expect("temp dir");
        let config = config_with_identity(Some(temp.path().to_string_lossy().into_owned()));

        let error = check_identity_file(&config, &mock_env(&[]))
            .expect_err("a directory is not a readable key file");
        let message = error.to_string();

        assert!(message.contains("not a regular file"), "{message}");
    }

    /// A `~/` path is expanded through the injected HOME.
    #[test]
    fn a_tilde_path_expands_through_the_injected_home() {
        let temp = TempDir::new().expect("temp dir");
        let home = camino::Utf8Path::from_path(temp.path()).expect("utf8 temp path");
        let dir = Dir::open_ambient_dir(home, ambient_authority()).expect("open home");
        dir.create_dir(".ssh").expect("create .ssh");
        dir.write(".ssh/id_ed25519", "key").expect("write key");
        let env = mock_env(&[("HOME", home.as_str())]);
        let config = config_with_identity(Some(String::from("~/.ssh/id_ed25519")));

        check_identity_file(&config, &env).expect("the expanded file exists");
    }

    /// An undecodable HOME is refused against the configured path.
    #[test]
    fn an_undecodable_home_is_refused() {
        let mut env = MockEnv::new();
        env.expect_raw().returning(|_| {
            Err(VarError::NotUnicode(std::ffi::OsString::from(
                "/home/\u{fffd}",
            )))
        });
        let config = config_with_identity(Some(String::from("~/.ssh/id_ed25519")));

        let error =
            check_identity_file(&config, &env).expect_err("an undecodable HOME must be refused");
        let message = error.to_string();

        assert!(message.contains("~/.ssh/id_ed25519"), "{message}");
        assert!(message.contains("not valid UTF-8"), "{message}");
    }
}
