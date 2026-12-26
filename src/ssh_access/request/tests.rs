//! Unit tests for request wiring.
//
// The behavioural suites exercise the same entry points with their
// scripted backends, so these tests focus on the mode-specific request
// effects.

use std::sync::atomic::{AtomicUsize, Ordering};

use super::*;
use crate::{
    ssh_access::{SshAccessRefusal, prepare},
    sync::SshAccessSetting,
};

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

/// A gated run request with a missing identity file refuses before the
/// project-key status query.
#[tokio::test]
async fn a_missing_identity_refuses_before_the_gate_query() {
    let env = mockable::MockEnv::new();
    let mut config = base_config(SshAccessSetting::ProjectKey);
    config.ssh_identity_file = Some(String::from("/nonexistent/mriya/id_ed25519"));
    let context = AccessContext {
        config: &config,
        env: &env,
        workspace: test_workspace(),
    };
    let mut request = run_request(None);
    let calls = AtomicUsize::new(0);

    let error = prepare_gated_request(
        context,
        |ctx| prepare_run_request(ctx, &mut request),
        || {
            calls.fetch_add(1, Ordering::SeqCst);
            std::future::ready(Ok::<_, String>(ProjectKeyStatus::Empty))
        },
    )
    .await
    .expect_err("a missing identity file must refuse");

    assert!(matches!(error, SshAccessError::IdentityFile { .. }));
    assert_eq!(calls.load(Ordering::SeqCst), 0, "the gate must not query");
}

/// A gated run request with an empty listing refuses and does not mutate the
/// request.
#[tokio::test]
async fn an_empty_listing_refuses_the_gated_run_request() {
    let env = mockable::MockEnv::new();
    let config = base_config(SshAccessSetting::ProjectKey);
    let context = AccessContext {
        config: &config,
        env: &env,
        workspace: test_workspace(),
    };
    let mut request = run_request(Some("#cloud-config\npackages: [jq]\n"));
    let before = request.clone();

    let error = prepare_gated_request(
        context,
        |ctx| prepare_run_request(ctx, &mut request),
        || std::future::ready(Ok::<_, String>(ProjectKeyStatus::Empty)),
    )
    .await
    .expect_err("an empty listing must refuse");

    assert!(matches!(
        error,
        SshAccessError::Refused(SshAccessRefusal::NoProjectKeys)
    ));
    assert_eq!(request, before);
}

/// A gated init request with an empty listing refuses and leaves the helper
/// payload unset.
#[tokio::test]
async fn an_empty_listing_refuses_the_gated_init_request() {
    let env = mockable::MockEnv::new();
    let config = base_config(SshAccessSetting::ProjectKey);
    let context = AccessContext {
        config: &config,
        env: &env,
        workspace: test_workspace(),
    };
    let mut request = init_request("#cloud-config\npackages: [jq]\n");

    let error = prepare_gated_request(
        context,
        |ctx| prepare_init_request(ctx, &mut request),
        || std::future::ready(Ok::<_, String>(ProjectKeyStatus::Empty)),
    )
    .await
    .expect_err("an empty listing must refuse");

    assert!(matches!(
        error,
        SshAccessError::Refused(SshAccessRefusal::NoProjectKeys)
    ));
    assert_eq!(request.helper_user_data, None);
}

/// Non-project-key modes pass the gate without querying the status.
#[rstest::rstest]
#[case::ephemeral(SshAccessSetting::Ephemeral)]
#[case::external(SshAccessSetting::External)]
#[tokio::test]
async fn non_project_key_gated_requests_skip_the_query(#[case] mode: SshAccessSetting) {
    let env = mockable::MockEnv::new();
    let config = base_config(mode);
    let context = AccessContext {
        config: &config,
        env: &env,
        workspace: test_workspace(),
    };
    let mut request = run_request(None);
    let calls = AtomicUsize::new(0);

    let prepared = prepare_gated_request(
        context,
        |ctx| prepare_run_request(ctx, &mut request),
        || {
            calls.fetch_add(1, Ordering::SeqCst);
            std::future::ready(Ok::<_, String>(ProjectKeyStatus::Empty))
        },
    )
    .await
    .expect("the route passes the gate");

    assert_eq!(calls.load(Ordering::SeqCst), 0, "no status query may run");
    prepared.close().expect("close removes any key");
}
