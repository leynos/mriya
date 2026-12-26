//! Wiring of prepared SSH access into the `run` and `init` requests.
//!
//! Both CLI workflows must prepare the access route before any billable
//! operation and attach the result to their request: `run` composes the key
//! script with operator user-data, while `init` gives the formatter helper the
//! key script alone. Keeping this wiring here, rather than inside the binary,
//! lets the behavioural scenarios drive the same production function and fail
//! if either attachment step is ever dropped.

use camino::Utf8Path;
use mockable::Env;

use super::{EphemeralKey, PreparedAccess, SshAccessError, check_identity_file, prepare_with};
use crate::{backend::InstanceRequest, init::InitRequest, sync::SyncConfig};

/// Local inputs shared by every SSH access preparation.
///
/// Grouping the configuration, environment, and workspace keeps the
/// preparation and wiring entry points to a small argument list while making
/// the three inputs explicit at every call site.
pub struct AccessContext<'a, E: Env + ?Sized> {
    /// Sync configuration selecting the access route.
    pub config: &'a SyncConfig,
    /// Environment used to expand a leading `~/` identity path.
    pub env: &'a E,
    /// Synchronized workspace outside which the ephemeral key directory is
    /// created.
    pub workspace: &'a Utf8Path,
}

impl<E: Env + ?Sized> Clone for AccessContext<'_, E> {
    fn clone(&self) -> Self { *self }
}

impl<E: Env + ?Sized> Copy for AccessContext<'_, E> {}

/// Prepares the SSH access route and checks its local prerequisites.
///
/// Preparation runs first, so an invalid combination such as `ssh_access =
/// ephemeral` with `ssh_identity_file` is reported as the configuration
/// conflict. The ephemeral key directory is created outside the synchronized
/// workspace, and a configured identity file is then checked for readability
/// through `env`, expanding a leading `~/` exactly as SSH and rsync do.
///
/// # Errors
///
/// Returns [`SshAccessError::InvalidConfig`] or the preparation variants when
/// the route cannot be prepared, and [`SshAccessError::IdentityFile`] when a
/// configured identity file is missing or unreadable.
///
/// # Examples
///
/// ```no_run
/// use camino::Utf8Path;
/// use mriya::{
///     ssh_access::{AccessContext, prepare_access},
///     sync::SyncConfig,
/// };
///
/// let config = SyncConfig::load_without_cli_args()?;
/// let env = mockable::DefaultEnv;
/// let context = AccessContext {
///     config: &config,
///     env: &env,
///     workspace: Utf8Path::new("."),
/// };
/// let prepared = prepare_access(context)?;
/// prepared.close()?;
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
pub fn prepare_access<E: Env + ?Sized>(
    context: AccessContext<'_, E>,
) -> Result<PreparedAccess, SshAccessError> {
    let workspace = context.workspace;
    prepare_access_with(context, |comment| {
        EphemeralKey::generate(comment, workspace)
    })
}

/// Prepares the SSH access route with an injected key generator.
///
/// Split from [`prepare_access`] so a test can exercise a generation failure
/// without depending on the operating system's random source.
///
/// # Errors
///
/// Returns the same failures as [`prepare_access`], plus whatever `generate`
/// returns.
pub fn prepare_access_with<E: Env + ?Sized>(
    context: AccessContext<'_, E>,
    generate: impl FnOnce(&str) -> Result<EphemeralKey, SshAccessError>,
) -> Result<PreparedAccess, SshAccessError> {
    let prepared = prepare_with(context.config, generate)?;
    check_identity_file(context.config, context.env)?;
    Ok(prepared)
}

/// Prepares the SSH access route and attaches its key script to a run request.
///
/// In `ephemeral` mode the key script is sent alone when the request has no
/// user-data and wrapped in a `multipart/mixed` document with the operator's
/// payload otherwise. Other modes leave the request untouched. A composition
/// failure drops the prepared key, removing its temporary directory, before
/// returning the error.
///
/// # Errors
///
/// Returns the preparation failures of [`prepare_access`] and
/// [`SshAccessError::UserDataComposition`] when the request's user-data cannot
/// be combined with the key script.
pub fn prepare_run_request<E: Env + ?Sized>(
    context: AccessContext<'_, E>,
    request: &mut InstanceRequest,
) -> Result<PreparedAccess, SshAccessError> {
    let workspace = context.workspace;
    prepare_run_request_with(context, request, |comment| {
        EphemeralKey::generate(comment, workspace)
    })
}

/// Prepares the SSH access route for a run request with an injected generator.
///
/// # Errors
///
/// Returns the failures described by [`prepare_run_request`], plus whatever
/// `generate` returns.
pub fn prepare_run_request_with<E: Env + ?Sized>(
    context: AccessContext<'_, E>,
    request: &mut InstanceRequest,
    generate: impl FnOnce(&str) -> Result<EphemeralKey, SshAccessError>,
) -> Result<PreparedAccess, SshAccessError> {
    let prepared = prepare_access_with(context, generate)?;
    prepared.apply_run_user_data(request)?;
    Ok(prepared)
}

/// Prepares the SSH access route and attaches the helper payload to an init
/// request.
///
/// The helper receives the key-installation script alone: caller user-data is
/// never forwarded to the formatter helper.
///
/// # Errors
///
/// Returns the preparation failures of [`prepare_access`].
pub fn prepare_init_request<E: Env + ?Sized>(
    context: AccessContext<'_, E>,
    request: &mut InitRequest,
) -> Result<PreparedAccess, SshAccessError> {
    let workspace = context.workspace;
    prepare_init_request_with(context, request, |comment| {
        EphemeralKey::generate(comment, workspace)
    })
}

/// Prepares the SSH access route for an init request with an injected
/// generator.
///
/// # Errors
///
/// Returns the failures described by [`prepare_init_request`], plus whatever
/// `generate` returns.
pub fn prepare_init_request_with<E: Env + ?Sized>(
    context: AccessContext<'_, E>,
    request: &mut InitRequest,
    generate: impl FnOnce(&str) -> Result<EphemeralKey, SshAccessError>,
) -> Result<PreparedAccess, SshAccessError> {
    let prepared = prepare_access_with(context, generate)?;
    request.helper_user_data = prepared.helper_user_data();
    Ok(prepared)
}

#[cfg(test)]
mod tests {
    //! Unit tests for request wiring.
    //
    // The behavioural suites exercise the same entry points with their
    // scripted backends, so these tests focus on the mode-specific request
    // effects.

    use super::*;
    use crate::{ssh_access::prepare, sync::SshAccessSetting};

    /// Workspace outside which the test key directory must be created.
    fn test_workspace() -> &'static Utf8Path { Utf8Path::new(env!("CARGO_MANIFEST_DIR")) }

    /// A base configuration matching the test fixtures.
    fn base_config(mode: SshAccessSetting) -> SyncConfig {
        SyncConfig {
            rsync_bin: String::from("rsync"),
            ssh_bin: String::from("ssh"),
            ssh_user: String::from("root"),
            remote_path: String::from("/remote"),
            ssh_batch_mode: true,
            ssh_strict_host_key_checking: false,
            ssh_known_hosts_file: String::from("/dev/null"),
            ssh_identity_file: None,
            volume_mount_path: String::from("/mriya"),
            route_build_caches: true,
            create_cache_directories: true,
            ssh_access: mode,
            ssh_identities_only: false,
        }
    }

    /// Builds a run request carrying `user_data`.
    fn run_request(user_data: Option<&str>) -> InstanceRequest {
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

    /// Prepares `request` in `mode` through the production context.
    fn prepare_in_mode<T>(
        mode: SshAccessSetting,
        request: &mut T,
        prepare: impl FnOnce(
            AccessContext<'_, mockable::DefaultEnv>,
            &mut T,
        ) -> Result<PreparedAccess, SshAccessError>,
    ) -> Result<PreparedAccess, SshAccessError> {
        let env = mockable::DefaultEnv;
        let config = base_config(mode);
        let context = AccessContext {
            config: &config,
            env: &env,
            workspace: test_workspace(),
        };
        prepare(context, request)
    }

    /// Ephemeral run preparation attaches the key script to the request.
    #[test]
    fn ephemeral_run_request_carries_the_key_script() {
        let mut request = run_request(None);
        let prepared = prepare_in_mode(
            SshAccessSetting::Ephemeral,
            &mut request,
            prepare_run_request,
        )
        .expect("ephemeral run preparation");

        assert_eq!(
            request.cloud_init_user_data.as_deref(),
            prepared.key_script()
        );
        prepared.close().expect("close removes the directory");
    }

    /// Non-ephemeral run preparation leaves the request's user-data unchanged.
    #[test]
    fn project_key_run_request_keeps_user_data() {
        let mut request = run_request(Some("#cloud-config\npackages: [jq]\n"));
        let prepared = prepare_in_mode(
            SshAccessSetting::ProjectKey,
            &mut request,
            prepare_run_request,
        )
        .expect("project-key preparation");

        assert_eq!(
            request.cloud_init_user_data.as_deref(),
            Some("#cloud-config\npackages: [jq]\n")
        );
        prepared.close().expect("close is a no-op");
    }

    /// Ephemeral preparation renders the script for root and the configured
    /// SSH user.
    #[test]
    fn ephemeral_script_targets_root_and_the_configured_user() {
        let config = SyncConfig {
            ssh_user: String::from("ubuntu"),
            ..base_config(SshAccessSetting::Ephemeral)
        };

        let prepared = prepare(&config, test_workspace()).expect("ephemeral preparation succeeds");
        let script = prepared.key_script().expect("ephemeral renders a script");

        assert!(script.contains("getent passwd root"), "{script}");
        assert!(script.contains("getent passwd ubuntu"), "{script}");
        prepared.close().expect("close removes the directory");
    }

    /// Ephemeral init preparation sets the helper payload to the script alone.
    #[test]
    fn ephemeral_init_request_sets_the_helper_payload() {
        let mut request = init_request("#cloud-config\npackages: [jq]\n");
        let prepared = prepare_in_mode(
            SshAccessSetting::Ephemeral,
            &mut request,
            prepare_init_request,
        )
        .expect("ephemeral init preparation");

        assert_eq!(request.helper_user_data.as_deref(), prepared.key_script());
        assert!(
            !request
                .helper_user_data
                .as_deref()
                .is_some_and(|data| data.contains("packages: [jq]"))
        );
        prepared.close().expect("close removes the directory");
    }

    /// Non-ephemeral init preparation leaves the helper payload unset.
    #[test]
    fn project_key_init_request_has_no_helper_payload() {
        let mut request = init_request("#cloud-config\npackages: [jq]\n");
        let prepared = prepare_in_mode(
            SshAccessSetting::ProjectKey,
            &mut request,
            prepare_init_request,
        )
        .expect("project-key init");

        assert_eq!(request.helper_user_data, None);
        prepared.close().expect("close is a no-op");
    }

    /// A configured identity file is checked before a run request is used.
    #[test]
    fn a_missing_identity_file_is_refused_without_changing_the_request() {
        let env = mockable::MockEnv::new();
        let mut config = base_config(SshAccessSetting::ProjectKey);
        config.ssh_identity_file = Some(String::from("/nonexistent/mriya/id_ed25519"));
        let context = AccessContext {
            config: &config,
            env: &env,
            workspace: test_workspace(),
        };
        let mut request = run_request(Some("#cloud-config\npackages: [jq]\n"));
        let before = request.clone();

        let error = prepare_run_request(context, &mut request)
            .expect_err("a missing identity file must refuse");

        assert!(matches!(error, SshAccessError::IdentityFile { .. }));
        assert_eq!(request, before);
    }

    /// Injected key-generation failures propagate and leave the request alone.
    #[test]
    fn a_generation_failure_leaves_the_run_request_alone() {
        let env = mockable::DefaultEnv;
        let config = base_config(SshAccessSetting::Ephemeral);
        let context = AccessContext {
            config: &config,
            env: &env,
            workspace: test_workspace(),
        };
        let mut request = run_request(Some("#cloud-config\npackages: [jq]\n"));
        let before = request.clone();

        let error = prepare_run_request_with(context, &mut request, |_| {
            Err(SshAccessError::KeyGeneration {
                message: String::from("no randomness"),
            })
        })
        .expect_err("the generator failure must propagate");

        assert!(matches!(error, SshAccessError::KeyGeneration { .. }));
        assert_eq!(request, before);
    }

    /// Builds an init request carrying caller user-data.
    fn init_request(caller_user_data: &str) -> InitRequest {
        let instance_request = InstanceRequest::builder()
            .image_label("ubuntu")
            .instance_type("DEV1-S")
            .zone("fr-par-1")
            .project_id("project")
            .architecture("x86_64")
            .cloud_init_user_data(Some(caller_user_data.to_owned()))
            .build()
            .expect("instance request builds");
        InitRequest::new(
            crate::volume::VolumeRequest::new("cache", 10_000_000_000, "fr-par-1", "project"),
            instance_request,
            false,
            crate::init::VolumeIdSource::None,
        )
    }
}
