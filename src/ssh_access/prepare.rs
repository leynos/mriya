//! Preparation of the SSH access route for one workflow invocation.
//!
//! [`prepare`] is the single entry point both `mriya run` and `mriya init`
//! call after loading configuration and before any billable operation. For
//! `project-key` and `external` it returns the configuration unchanged and no
//! key. For `ephemeral` it generates a key pair, renders the key-installation
//! script, derives a [`SyncConfig`] whose identity is the generated private
//! key with `IdentitiesOnly=yes`, and keeps the guard alive until the caller
//! closes it after teardown.

use camino::Utf8Path;
use uuid::Uuid;

use super::{EphemeralKey, KeyAccounts, SshAccessError, compose_user_data, render_install_script};
use crate::{
    backend::InstanceRequest,
    sync::{SshAccessMode, SyncConfig},
};

/// The prepared SSH access route for one invocation.
///
/// The guard is owned here so the caller cannot drop the private key while a
/// workflow that relies on it is still running.
#[derive(Debug)]
pub struct PreparedAccess {
    /// The generated key, present only in `ephemeral` mode.
    key: Option<EphemeralKey>,
    /// The configuration derived for this invocation.
    config: SyncConfig,
    /// The key-installation script, present only in `ephemeral` mode.
    key_script: Option<String>,
}

impl PreparedAccess {
    /// Returns the sync configuration to build the syncer from.
    ///
    /// In `ephemeral` mode the identity is the generated private key and
    /// `ssh_identities_only` is true; in the other modes this is the
    /// configuration that was passed to [`prepare`].
    #[must_use]
    pub const fn config(&self) -> &SyncConfig { &self.config }

    /// Returns the generated key guard, when one was created.
    #[must_use]
    pub const fn key(&self) -> Option<&EphemeralKey> { self.key.as_ref() }

    /// Returns the key-installation script, when one was rendered.
    #[must_use]
    pub fn key_script(&self) -> Option<&str> { self.key_script.as_deref() }

    /// Composes the key script with `request`'s current user-data and stores
    /// the result back on the request.
    ///
    /// The request is left untouched in `project-key` and `external` modes. In
    /// `ephemeral` mode the script is sent alone when the request has no
    /// user-data, and wrapped in a `multipart/mixed` document with the
    /// operator's payload otherwise. A payload that cannot be wrapped leaves
    /// the request untouched and returns the actionable error.
    ///
    /// # Errors
    ///
    /// Returns [`SshAccessError::UserDataComposition`] when the request's
    /// user-data cannot be combined with the key script.
    pub fn apply_run_user_data(&self, request: &mut InstanceRequest) -> Result<(), SshAccessError> {
        let Some(script) = self.key_script.as_deref() else {
            return Ok(());
        };
        let composed = compose_user_data(script, request.cloud_init_user_data.as_deref())?;
        request.cloud_init_user_data = Some(composed);
        Ok(())
    }

    /// Returns the helper payload for `mriya init`, if any.
    ///
    /// The helper receives the key-installation script alone: caller
    /// user-data is never forwarded to the formatter helper.
    ///
    /// # Errors
    ///
    /// This operation cannot fail today; the `Result` keeps the call shape
    /// uniform with [`PreparedAccess::apply_run_user_data`].
    pub fn helper_user_data(&self) -> Result<Option<String>, SshAccessError> {
        Ok(self.key_script.clone())
    }

    /// Removes the generated private key, reporting any failure.
    ///
    /// # Errors
    ///
    /// Returns [`SshAccessError::Cleanup`] when the temporary directory cannot
    /// be removed. Dropping the value still attempts removal, so a failure
    /// here is a warning rather than a leak of the workflow's result.
    pub fn close(self) -> Result<(), SshAccessError> {
        self.key.map_or(Ok(()), EphemeralKey::close)
    }
}

/// Prepares the SSH access route for `config` in `workspace`.
///
/// For `project-key` and `external`, returns `config` unchanged and no key.
/// For `ephemeral`, validates `config`, generates a key pair whose private
/// directory lies outside `workspace`, renders the key-installation script for
/// `config.ssh_user`, and returns a configuration whose identity is the
/// generated key with `ssh_identities_only` enabled.
///
/// # Errors
///
/// Returns [`SshAccessError::InvalidConfig`] when `config` fails validation,
/// including the `ephemeral` plus `ssh_identity_file` conflict, and the key
/// generation or filesystem variants when the key cannot be created.
///
/// # Examples
///
/// ```no_run
/// use camino::Utf8Path;
/// use mriya::{ssh_access::prepare, sync::SyncConfig};
///
/// let config = SyncConfig::load_without_cli_args()?;
/// let workspace = Utf8Path::new(".");
/// let prepared = prepare(&config, workspace)?;
/// assert_eq!(prepared.config().ssh_access, config.ssh_access);
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
pub fn prepare(
    config: &SyncConfig,
    workspace: &Utf8Path,
) -> Result<PreparedAccess, SshAccessError> {
    prepare_with(config, |comment| EphemeralKey::generate(comment, workspace))
}

/// Prepares the SSH access route with an injected key generator.
///
/// Split from [`prepare`] so a test can exercise a generation failure without
/// depending on the operating system's random source.
///
/// # Errors
///
/// Returns the same failures as [`prepare`], plus whatever `generate` returns.
pub fn prepare_with(
    config: &SyncConfig,
    generate: impl FnOnce(&str) -> Result<EphemeralKey, SshAccessError>,
) -> Result<PreparedAccess, SshAccessError> {
    config.validate()?;
    if config.ssh_access != SshAccessMode::Ephemeral {
        return Ok(PreparedAccess {
            key: None,
            config: config.clone(),
            key_script: None,
        });
    }

    let comment = format!("mriya-ephemeral-{}", Uuid::new_v4().simple());
    let key = generate(&comment)?;
    let accounts = KeyAccounts::for_user(&config.ssh_user);
    let key_script = render_install_script(key.authorized_key(), &accounts);
    let mut derived = config.clone();
    derived.ssh_identity_file = Some(key.private_key_path().to_string());
    derived.ssh_identities_only = true;

    Ok(PreparedAccess {
        key: Some(key),
        config: derived,
        key_script: Some(key_script),
    })
}

#[cfg(test)]
mod tests {
    //! Unit tests for access preparation.

    use super::*;
    use crate::sync::SshAccessMode;

    /// Workspace outside which the test key directory must be created.
    fn test_workspace() -> &'static Utf8Path { Utf8Path::new(env!("CARGO_MANIFEST_DIR")) }

    /// A base configuration matching the test fixtures.
    fn base_config() -> SyncConfig {
        SyncConfig {
            rsync_bin: String::from("rsync"),
            ssh_bin: String::from("ssh"),
            ssh_user: String::from("ubuntu"),
            remote_path: String::from("/remote"),
            ssh_batch_mode: true,
            ssh_strict_host_key_checking: false,
            ssh_known_hosts_file: String::from("/dev/null"),
            ssh_identity_file: None,
            volume_mount_path: String::from("/mriya"),
            route_build_caches: true,
            create_cache_directories: true,
            ssh_access: SshAccessMode::ProjectKey,
            ssh_identities_only: false,
        }
    }

    /// `project-key` and `external` return no key and the unchanged config.
    #[rstest::rstest]
    #[case::project_key(SshAccessMode::ProjectKey)]
    #[case::external(SshAccessMode::External)]
    fn non_ephemeral_modes_return_no_key_and_unchanged_config(#[case] mode: SshAccessMode) {
        let config = SyncConfig {
            ssh_access: mode,
            ..base_config()
        };

        let prepared =
            prepare(&config, test_workspace()).expect("non-ephemeral preparation succeeds");

        assert!(prepared.key().is_none());
        assert!(prepared.key_script().is_none());
        assert_eq!(prepared.config(), &config);
    }

    /// `ephemeral` derives an identity, enables `IdentitiesOnly`, and keeps
    /// the generated key alive until close.
    #[test]
    fn ephemeral_derives_the_identity_and_identities_only() {
        let config = SyncConfig {
            ssh_access: SshAccessMode::Ephemeral,
            ..base_config()
        };

        let prepared = prepare(&config, test_workspace()).expect("ephemeral preparation succeeds");
        let key_path = prepared
            .key()
            .expect("ephemeral mode owns a key")
            .private_key_path()
            .clone();

        assert_eq!(
            prepared.config().ssh_identity_file.as_deref(),
            Some(key_path.as_str())
        );
        assert!(prepared.config().ssh_identities_only);
        assert_eq!(prepared.config().ssh_access, SshAccessMode::Ephemeral);
        assert!(key_path.exists(), "the key file exists until close");
        prepared.close().expect("close removes the directory");
        assert!(!key_path.exists());
    }

    /// The rendered script installs for root and the configured user.
    #[test]
    fn ephemeral_script_targets_root_and_the_configured_user() {
        let config = SyncConfig {
            ssh_access: SshAccessMode::Ephemeral,
            ssh_user: String::from("ubuntu"),
            ..base_config()
        };

        let prepared = prepare(&config, test_workspace()).expect("ephemeral preparation succeeds");
        let script = prepared.key_script().expect("ephemeral renders a script");

        assert!(script.contains("getent passwd root"), "{script}");
        assert!(script.contains("getent passwd ubuntu"), "{script}");
        prepared.close().expect("close removes the directory");
    }

    /// Applying user-data with no payload sends the script alone.
    #[test]
    fn applying_with_no_payload_sends_the_script_alone() {
        let config = SyncConfig {
            ssh_access: SshAccessMode::Ephemeral,
            ..base_config()
        };
        let prepared = prepare(&config, test_workspace()).expect("ephemeral preparation succeeds");
        let mut request = request_with_user_data(None);

        prepared
            .apply_run_user_data(&mut request)
            .expect("no payload composes");

        assert_eq!(
            request.cloud_init_user_data.as_deref(),
            prepared.key_script()
        );
        prepared.close().expect("close removes the directory");
    }

    /// Applying user-data with a recognized payload wraps it in multipart.
    #[test]
    fn applying_with_a_recognized_payload_wraps_it_in_multipart() {
        let config = SyncConfig {
            ssh_access: SshAccessMode::Ephemeral,
            ..base_config()
        };
        let prepared = prepare(&config, test_workspace()).expect("ephemeral preparation succeeds");
        let mut request = request_with_user_data(Some("#cloud-config\npackages: [jq]\n"));

        prepared
            .apply_run_user_data(&mut request)
            .expect("recognized payload composes");

        let composed = request
            .cloud_init_user_data
            .as_deref()
            .expect("composed user-data");
        assert!(
            composed.starts_with("Content-Type: multipart/mixed;"),
            "{composed}"
        );
        assert!(composed.contains("packages: [jq]"), "{composed}");
        prepared.close().expect("close removes the directory");
    }

    /// An unsupported payload is refused and leaves the request untouched.
    #[test]
    fn applying_with_an_unsupported_payload_refuses_and_leaves_the_request() {
        let config = SyncConfig {
            ssh_access: SshAccessMode::Ephemeral,
            ..base_config()
        };
        let prepared = prepare(&config, test_workspace()).expect("ephemeral preparation succeeds");
        let original = String::from("plain text payload");
        let mut request = request_with_user_data(Some(&original));

        let error = prepared
            .apply_run_user_data(&mut request)
            .expect_err("unsupported payload must be refused");

        assert!(
            matches!(error, SshAccessError::UserDataComposition { .. }),
            "unexpected error: {error:?}"
        );
        assert_eq!(
            request.cloud_init_user_data.as_deref(),
            Some(original.as_str())
        );
        prepared.close().expect("close removes the directory");
    }

    /// The helper payload is the script alone, never caller user-data.
    #[test]
    fn helper_user_data_is_the_script_alone() {
        let config = SyncConfig {
            ssh_access: SshAccessMode::Ephemeral,
            ..base_config()
        };
        let prepared = prepare(&config, test_workspace()).expect("ephemeral preparation succeeds");

        let helper = prepared
            .helper_user_data()
            .expect("helper payload is computed")
            .expect("ephemeral supplies a helper payload");

        assert_eq!(Some(helper.as_str()), prepared.key_script());
        prepared.close().expect("close removes the directory");
    }

    /// A generation failure is propagated without creating a key.
    #[test]
    fn a_generation_failure_is_propagated() {
        let config = SyncConfig {
            ssh_access: SshAccessMode::Ephemeral,
            ..base_config()
        };

        let error = prepare_with(&config, |_| {
            Err(SshAccessError::KeyGeneration {
                message: String::from("no randomness"),
            })
        })
        .expect_err("the generator failure must propagate");

        assert!(matches!(error, SshAccessError::KeyGeneration { .. }));
    }

    /// The ephemeral plus identity-file conflict is refused by preparation.
    #[test]
    fn the_ephemeral_identity_conflict_is_refused() {
        let config = SyncConfig {
            ssh_access: SshAccessMode::Ephemeral,
            ssh_identity_file: Some(String::from("/keys/id_ed25519")),
            ..base_config()
        };

        let error = prepare(&config, test_workspace()).expect_err("the conflict must be refused");

        assert!(matches!(
            error,
            SshAccessError::InvalidConfig(crate::sync::SyncError::SshAccessConflict)
        ));
    }

    /// Builds an instance request carrying `user_data`.
    fn request_with_user_data(user_data: Option<&str>) -> InstanceRequest {
        InstanceRequest::builder()
            .image_label("ubuntu")
            .instance_type("DEV1-S")
            .zone("fr-par-1")
            .project_id("project")
            .architecture("x86_64")
            .cloud_init_user_data(user_data.map(str::to_owned))
            .build()
            .expect("request builds")
    }
}
