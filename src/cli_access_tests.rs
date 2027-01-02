//! Tests for the CLI's production SSH access request-preparation wrappers.
//!
//! Each test calls the same function `run_command` or `init_command` calls, so
//! dropping the attachment step from either wrapper fails the test. The
//! fixtures live outside the production module to keep it inside the module
//! size budget.

use std::{
    env::VarError,
    future::Future,
    sync::atomic::{AtomicUsize, Ordering},
};

use camino::Utf8Path;
use cap_std::{ambient_authority, fs_utf8::Dir};
use mockable::MockEnv;
use mriya::{
    InitRequest,
    InstanceRequest,
    ProjectKeyStatus,
    VolumeIdSource,
    VolumeRequest,
    ssh_access::{AccessContext, SshAccessError, SshAccessRefusal},
    sync::{SshAccessSetting, SyncConfig},
};
use tempfile::TempDir;

use crate::{CliError, cli_access};

/// Builds an ephemeral sync configuration with no configured identity.
fn ephemeral_config() -> SyncConfig {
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
        ssh_access: SshAccessSetting::Ephemeral,
        ssh_identities_only: false,
    }
}

/// An environment answering `HOME` with `home`.
fn home_env(home: &str) -> MockEnv {
    let raw_home = home.to_owned();
    let string_home = home.to_owned();
    let mut env = MockEnv::new();
    env.expect_raw().returning(move |key| {
        if key == "HOME" {
            Ok(raw_home.clone())
        } else {
            Err(VarError::NotPresent)
        }
    });
    env.expect_string()
        .returning(move |key| (key == "HOME").then(|| string_home.clone()));
    env
}

/// Builds a run request with the supplied user-data.
fn run_request(user_data: Option<&str>) -> InstanceRequest {
    let mut request = InstanceRequest::builder()
        .image_label("ubuntu")
        .instance_type("DEV1-S")
        .zone("fr-par-1")
        .project_id("project")
        .architecture("x86_64")
        .build()
        .expect("run request builds");
    request.cloud_init_user_data = user_data.map(str::to_owned);
    request
}

/// Builds an init request carrying caller user-data.
fn init_request() -> InitRequest {
    let instance_request = run_request(Some("#cloud-config\npackages: [jq]\n"));
    InitRequest::new(
        VolumeRequest::new("cache", 10_000_000_000, "fr-par-1", "project"),
        instance_request,
        false,
        VolumeIdSource::None,
    )
}

/// The production run wrapper composes the ephemeral key script with the
/// operator's user-data on the request.
#[rstest::rstest]
#[case::script_alone(None)]
#[case::cloud_config(Some("#cloud-config\npackages: [jq]\n"))]
#[tokio::test]
async fn prepare_run_request_attaches_the_key_script(#[case] user_data: Option<&str>) {
    let workspace_dir = TempDir::new().expect("workspace");
    let workspace = Utf8Path::from_path(workspace_dir.path()).expect("utf8 workspace");
    let home_dir = TempDir::new().expect("home");
    let home = Utf8Path::from_path(home_dir.path()).expect("utf8 home");
    let config = ephemeral_config();
    let env = home_env(home.as_str());
    let mut request = run_request(user_data);

    let prepared = cli_access::prepare_gated_run_request(
        AccessContext {
            config: &config,
            env: &env,
            workspace,
        },
        &mut request,
        || std::future::ready(Ok::<_, String>(ProjectKeyStatus::Present { count: 1 })),
    )
    .await
    .expect("ephemeral run preparation");

    let script = prepared.key_script().expect("ephemeral renders a script");
    let attached = request
        .cloud_init_user_data
        .as_deref()
        .expect("run request carries user-data");
    match user_data {
        None => assert_eq!(attached, script),
        Some(payload) => {
            assert!(
                attached.starts_with("Content-Type: multipart/mixed; boundary="),
                "the script composes with the operator payload: {attached}"
            );
            assert!(attached.contains("00-mriya-key.sh"), "{attached}");
            assert!(attached.contains(payload), "{attached}");
        }
    }
    prepared.close().expect("close removes the directory");
}

/// The production init wrapper hands the helper the key script alone.
#[tokio::test]
async fn prepare_init_request_attaches_only_the_key_script() {
    let workspace_dir = TempDir::new().expect("workspace");
    let workspace = Utf8Path::from_path(workspace_dir.path()).expect("utf8 workspace");
    let home_dir = TempDir::new().expect("home");
    let home = Utf8Path::from_path(home_dir.path()).expect("utf8 home");
    let config = ephemeral_config();
    let env = home_env(home.as_str());
    let mut request = init_request();

    let prepared = cli_access::prepare_gated_init_request(
        AccessContext {
            config: &config,
            env: &env,
            workspace,
        },
        &mut request,
        || std::future::ready(Ok::<_, String>(ProjectKeyStatus::Present { count: 1 })),
    )
    .await
    .expect("ephemeral init preparation");

    let script = prepared.key_script().expect("ephemeral renders a script");
    assert_eq!(request.helper_user_data.as_deref(), Some(script));
    assert!(
        !request
            .helper_user_data
            .as_deref()
            .is_some_and(|data| data.contains("packages: [jq]")),
        "caller user-data must not reach the helper"
    );
    prepared.close().expect("close removes the directory");
}

/// A refused preparation is reported through `CliError::SshAccess` with the
/// operator remedy rendered.
#[tokio::test]
async fn a_refused_preparation_renders_the_operator_remedy() {
    let workspace_dir = TempDir::new().expect("workspace");
    let workspace = Utf8Path::from_path(workspace_dir.path()).expect("utf8 workspace");
    let home_dir = TempDir::new().expect("home");
    let home_string = home_dir.path().to_string_lossy().into_owned();
    let mut config = ephemeral_config();
    config.ssh_access = SshAccessSetting::ProjectKey;
    config.ssh_identity_file = Some(String::from("/nonexistent/mriya/id_ed25519"));
    let env = home_env(&home_string);
    let mut request = run_request(None);

    let error = cli_access::prepare_gated_run_request(
        AccessContext {
            config: &config,
            env: &env,
            workspace,
        },
        &mut request,
        || std::future::ready(Ok::<_, String>(ProjectKeyStatus::Present { count: 1 })),
    )
    .await
    .expect_err("a missing identity file is refused");

    assert!(
        error
            .to_string()
            .contains("MRIYA_SYNC_SSH_ACCESS=ephemeral"),
        "the CLI error must render the operator remedy: {error}"
    );
}

/// A cleanup failure is warned on the supplied writer.
#[test]
fn close_access_is_silent_for_a_non_ephemeral_route() {
    let workspace_dir = TempDir::new().expect("workspace");
    let workspace = Utf8Path::from_path(workspace_dir.path()).expect("utf8 workspace");
    let mut config = ephemeral_config();
    config.ssh_access = SshAccessSetting::ProjectKey;
    let prepared = mriya::ssh_access::prepare(&config, workspace).expect("project-key preparation");
    let mut stderr = Vec::new();

    cli_access::close_access(prepared, &mut stderr);

    assert!(stderr.is_empty(), "no warning is expected: {stderr:?}");
}

/// A status future returning `Present` and recording its calls.
fn counted_status(
    calls: &AtomicUsize,
) -> impl Future<Output = Result<ProjectKeyStatus, String>> + '_ {
    calls.fetch_add(1, Ordering::SeqCst);
    std::future::ready(Ok(ProjectKeyStatus::Present { count: 1 }))
}

/// The gated run wrapper refuses a missing identity file before querying the
/// project-key status.
#[tokio::test]
async fn a_missing_identity_file_refuses_before_the_gate_status_query() {
    let workspace_dir = TempDir::new().expect("workspace");
    let workspace = Utf8Path::from_path(workspace_dir.path()).expect("utf8 workspace");
    let mut config = ephemeral_config();
    config.ssh_access = SshAccessSetting::ProjectKey;
    config.ssh_identity_file = Some(String::from("/nonexistent/mriya/id_ed25519"));
    let env = home_env("/tmp");
    let mut request = run_request(None);
    let calls = AtomicUsize::new(0);

    let error = cli_access::prepare_gated_run_request(
        AccessContext {
            config: &config,
            env: &env,
            workspace,
        },
        &mut request,
        || counted_status(&calls),
    )
    .await
    .expect_err("a missing identity file is refused");

    assert!(matches!(
        error,
        CliError::SshAccess {
            error: SshAccessError::IdentityFile { .. }
        }
    ));
    assert_eq!(calls.load(Ordering::SeqCst), 0, "no status query may run");
}

/// The gated init wrapper refuses a missing identity file before querying the
/// project-key status.
#[tokio::test]
async fn init_missing_identity_refuses_before_the_gate_status_query() {
    let workspace_dir = TempDir::new().expect("workspace");
    let workspace = Utf8Path::from_path(workspace_dir.path()).expect("utf8 workspace");
    let mut config = ephemeral_config();
    config.ssh_access = SshAccessSetting::ProjectKey;
    config.ssh_identity_file = Some(String::from("/nonexistent/mriya/id_ed25519"));
    let env = home_env("/tmp");
    let mut request = init_request();
    let calls = AtomicUsize::new(0);

    let error = cli_access::prepare_gated_init_request(
        AccessContext {
            config: &config,
            env: &env,
            workspace,
        },
        &mut request,
        || counted_status(&calls),
    )
    .await
    .expect_err("a missing identity file is refused");

    assert!(matches!(
        error,
        CliError::SshAccess {
            error: SshAccessError::IdentityFile { .. }
        }
    ));
    assert_eq!(calls.load(Ordering::SeqCst), 0, "no status query may run");
}

/// The gated run wrapper maps an empty project-key listing to the refusal.
#[tokio::test]
async fn the_gated_run_wrapper_refuses_an_empty_project_key_listing() {
    let workspace_dir = TempDir::new().expect("workspace");
    let workspace = Utf8Path::from_path(workspace_dir.path()).expect("utf8 workspace");
    let identity_dir = TempDir::new().expect("identity");
    let identity_root = Utf8Path::from_path(identity_dir.path()).expect("utf8 identity");
    let dir = Dir::open_ambient_dir(identity_root, ambient_authority()).expect("open identity");
    dir.write("id_ed25519", "key").expect("write identity");
    let mut config = ephemeral_config();
    config.ssh_access = SshAccessSetting::ProjectKey;
    config.ssh_identity_file = Some(identity_root.join("id_ed25519").into_string());
    let env = home_env("/tmp");
    let mut request = run_request(None);
    let calls = AtomicUsize::new(0);

    let error = cli_access::prepare_gated_run_request(
        AccessContext {
            config: &config,
            env: &env,
            workspace,
        },
        &mut request,
        || {
            calls.fetch_add(1, Ordering::SeqCst);
            std::future::ready(Ok::<_, String>(ProjectKeyStatus::Empty))
        },
    )
    .await
    .expect_err("an empty listing is refused");

    assert!(matches!(
        error,
        CliError::SshAccess {
            error: SshAccessError::Refused(SshAccessRefusal::NoProjectKeys)
        }
    ));
    assert_eq!(calls.load(Ordering::SeqCst), 1);
}

/// Non-project-key modes pass the gated wrappers without querying the status.
#[rstest::rstest]
#[case::ephemeral(SshAccessSetting::Ephemeral)]
#[case::external(SshAccessSetting::External)]
#[tokio::test]
async fn non_project_key_modes_skip_the_gate_status_query(#[case] mode: SshAccessSetting) {
    let workspace_dir = TempDir::new().expect("workspace");
    let workspace = Utf8Path::from_path(workspace_dir.path()).expect("utf8 workspace");
    let mut config = ephemeral_config();
    config.ssh_access = mode;
    config.ssh_identity_file = None;
    let env = home_env("/tmp");
    let mut request = run_request(None);
    let calls = AtomicUsize::new(0);

    let prepared = cli_access::prepare_gated_run_request(
        AccessContext {
            config: &config,
            env: &env,
            workspace,
        },
        &mut request,
        || counted_status(&calls),
    )
    .await
    .expect("the route passes the gate");

    assert_eq!(calls.load(Ordering::SeqCst), 0, "no status query may run");
    prepared.close().expect("close removes any key");
}
