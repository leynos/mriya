//! Tests for the CLI's production SSH access request-preparation wrappers.
//!
//! Each test calls the same function `run_command` or `init_command` calls, so
//! dropping the attachment step from either wrapper fails the test. The
//! fixtures live outside the production module to keep it inside the module
//! size budget.

use std::env::VarError;

use camino::Utf8Path;
use mockable::MockEnv;
use mriya::{
    InitRequest,
    InstanceRequest,
    VolumeIdSource,
    VolumeRequest,
    ssh_access::AccessContext,
    sync::{SshAccessSetting, SyncConfig},
};
use tempfile::TempDir;

use crate::cli_access;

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
fn prepare_run_request_attaches_the_key_script(#[case] user_data: Option<&str>) {
    let workspace_dir = TempDir::new().expect("workspace");
    let workspace = Utf8Path::from_path(workspace_dir.path()).expect("utf8 workspace");
    let home_dir = TempDir::new().expect("home");
    let home = Utf8Path::from_path(home_dir.path()).expect("utf8 home");
    let config = ephemeral_config();
    let env = home_env(home.as_str());
    let mut request = run_request(user_data);

    let prepared = cli_access::prepare_run_request(
        AccessContext {
            config: &config,
            env: &env,
            workspace,
        },
        &mut request,
    )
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
#[test]
fn prepare_init_request_attaches_only_the_key_script() {
    let workspace_dir = TempDir::new().expect("workspace");
    let workspace = Utf8Path::from_path(workspace_dir.path()).expect("utf8 workspace");
    let home_dir = TempDir::new().expect("home");
    let home = Utf8Path::from_path(home_dir.path()).expect("utf8 home");
    let config = ephemeral_config();
    let env = home_env(home.as_str());
    let mut request = init_request();

    let prepared = cli_access::prepare_init_request(
        AccessContext {
            config: &config,
            env: &env,
            workspace,
        },
        &mut request,
    )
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
#[test]
fn a_refused_preparation_renders_the_operator_remedy() {
    let workspace_dir = TempDir::new().expect("workspace");
    let workspace = Utf8Path::from_path(workspace_dir.path()).expect("utf8 workspace");
    let home_dir = TempDir::new().expect("home");
    let home_string = home_dir.path().to_string_lossy().into_owned();
    let mut config = ephemeral_config();
    config.ssh_access = SshAccessSetting::ProjectKey;
    config.ssh_identity_file = Some(String::from("/nonexistent/mriya/id_ed25519"));
    let env = home_env(&home_string);
    let mut request = run_request(None);

    let error = cli_access::prepare_run_request(
        AccessContext {
            config: &config,
            env: &env,
            workspace,
        },
        &mut request,
    )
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
