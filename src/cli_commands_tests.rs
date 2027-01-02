//! Unit tests for the binary's cloud-init flag rewording.
//!
//! `resolve_cloud_init_for_run_with` maps every cloud-init failure onto a
//! `CliError::InvalidCloudInit` message naming the CLI flags. These tests
//! exercise each failure variant through the public resolver with an injected
//! environment and capability-scoped temporary files, so no test reads or
//! mutates the process environment.

use std::ffi::OsString;

use camino::Utf8Path;
use cap_std::{ambient_authority, fs_utf8::Dir};
use rstest::rstest;

use super::*;

/// Builds a run command carrying the supplied cloud-init flags.
fn command_with_flags(cloud_init: Option<&str>, cloud_init_file: Option<&str>) -> RunCommand {
    RunCommand {
        instance_type: None,
        image: None,
        cloud_init: cloud_init.map(str::to_owned),
        cloud_init_file: cloud_init_file.map(str::to_owned),
        timeout_seconds: None,
        command: vec![String::from("echo")],
    }
}

/// Builds a minimal instance request with every required field populated.
fn empty_request() -> InstanceRequest {
    InstanceRequest {
        image_label: String::from("Ubuntu"),
        instance_type: String::from("DEV1-S"),
        zone: String::from("fr-par-1"),
        project_id: String::from("project"),
        organisation_id: None,
        architecture: String::from("x86_64"),
        volume_id: None,
        boot_volume: mriya::BootVolumeRequest::default(),
        cloud_init_user_data: None,
    }
}

/// An environment that reports `HOME` as unset.
fn unset_environment() -> mockable::MockEnv {
    let mut env = mockable::MockEnv::new();
    env.expect_raw()
        .returning(|_| Err(std::env::VarError::NotPresent));
    env.expect_string().returning(|_| None);
    env
}

/// An environment whose `HOME` is not valid UTF-8.
fn undecodable_home_environment() -> mockable::MockEnv {
    let mut env = mockable::MockEnv::new();
    env.expect_raw().returning(|_| {
        Err(std::env::VarError::NotUnicode(OsString::from(
            "/home/\u{fffd}",
        )))
    });
    env.expect_string().returning(|_| None);
    env
}

/// Creates a capability-scoped temporary directory holding `content`.
fn temp_file(content: &str) -> (tempfile::TempDir, String) {
    let tmp = tempfile::TempDir::new().expect("a temporary directory should be created");
    let root = Utf8Path::from_path(tmp.path()).expect("the temporary path should be UTF-8");
    let dir = Dir::open_ambient_dir(root.to_path_buf(), ambient_authority())
        .expect("the temporary directory should open");
    dir.write("user-data.txt", content)
        .expect("the fixture file should be written");
    let path = tmp
        .path()
        .join("user-data.txt")
        .to_str()
        .expect("the fixture path should be UTF-8")
        .to_owned();
    (tmp, path)
}

#[test]
fn inline_and_file_flags_are_mutually_exclusive() {
    let args = command_with_flags(Some("#cloud-config"), Some("/tmp/user-data.txt"));

    let err = resolve_cloud_init_for_run_with(&args, &unset_environment())
        .expect_err("both flags must be rejected");

    assert!(
        matches!(err, CliError::InvalidCloudInit(ref message) if message.contains("provide only one of --cloud-init or --cloud-init-file")),
        "{err:?}"
    );
}

#[rstest]
#[case::empty("")]
#[case::whitespace("   \n\t")]
fn blank_inline_payload_is_rejected(#[case] payload: &str) {
    let args = command_with_flags(Some(payload), None);

    let err = resolve_cloud_init_for_run_with(&args, &unset_environment())
        .expect_err("a blank inline payload must be rejected");

    assert!(
        matches!(err, CliError::InvalidCloudInit(ref message) if message.contains("--cloud-init must not be empty or whitespace")),
        "{err:?}"
    );
}

#[test]
fn blank_file_flag_is_rejected() {
    let args = command_with_flags(None, Some("   "));

    let err = resolve_cloud_init_for_run_with(&args, &unset_environment())
        .expect_err("a blank file path must be rejected");

    assert!(
        matches!(err, CliError::InvalidCloudInit(ref message) if message.contains("--cloud-init-file must not be empty or whitespace")),
        "{err:?}"
    );
}

#[test]
fn empty_file_content_is_rejected() {
    let (_guard, path) = temp_file("  \n");
    let args = command_with_flags(None, Some(&path));

    let err = resolve_cloud_init_for_run_with(&args, &unset_environment())
        .expect_err("an empty file must be rejected");

    assert!(
        matches!(err, CliError::InvalidCloudInit(ref message) if message.contains("--cloud-init-file must not be empty")),
        "{err:?}"
    );
}

#[test]
fn unreadable_file_reports_the_path_and_cause() {
    let tmp = tempfile::TempDir::new().expect("a temporary directory should be created");
    let path = tmp
        .path()
        .join("missing.txt")
        .to_str()
        .expect("the fixture path should be UTF-8")
        .to_owned();
    let args = command_with_flags(None, Some(&path));

    let err = resolve_cloud_init_for_run_with(&args, &unset_environment())
        .expect_err("a missing file must be reported");

    assert!(
        matches!(err, CliError::InvalidCloudInit(ref message) if message.contains("failed to read --cloud-init-file") && message.contains("missing.txt")),
        "{err:?}"
    );
}

#[test]
fn undecodable_home_is_reported_for_a_tilde_path() {
    let args = command_with_flags(None, Some("~/user-data.txt"));

    let err = resolve_cloud_init_for_run_with(&args, &undecodable_home_environment())
        .expect_err("an undecodable HOME must be reported");

    assert!(
        matches!(err, CliError::InvalidCloudInit(ref message) if message.contains("cannot expand --cloud-init-file") && message.contains("~/user-data.txt")),
        "{err:?}"
    );
}

#[test]
fn a_valid_inline_payload_passes_through_unchanged() {
    let args = command_with_flags(Some("#cloud-config\n"), None);

    let resolved = resolve_cloud_init_for_run_with(&args, &unset_environment())
        .expect("a valid inline payload should resolve");

    assert_eq!(resolved.as_deref(), Some("#cloud-config\n"));
}

#[test]
fn tilde_file_path_expands_through_the_injected_home() {
    let tmp = tempfile::TempDir::new().expect("a temporary home should be created");
    let home = Utf8Path::from_path(tmp.path()).expect("the temporary home should be UTF-8");
    let dir = Dir::open_ambient_dir(home, ambient_authority()).expect("the home should open");
    dir.write("user-data.txt", "tilde-user-data")
        .expect("the fixture should be written");
    let home_value = home.as_str().to_owned();
    let mut env = mockable::MockEnv::new();
    env.expect_string()
        .returning(move |key| (key == "HOME").then(|| home_value.clone()));
    let raw_home = home.as_str().to_owned();
    env.expect_raw().returning(move |key| {
        (key == "HOME")
            .then(|| raw_home.clone())
            .ok_or(std::env::VarError::NotPresent)
    });
    let args = command_with_flags(None, Some("~/user-data.txt"));

    let resolved = resolve_cloud_init_for_run_with(&args, &env)
        .expect("the tilde path should expand through the injected home");

    assert_eq!(resolved.as_deref(), Some("tilde-user-data"));
}

#[test]
fn no_cloud_init_flags_resolve_to_none() {
    let args = command_with_flags(None, None);

    let resolved = resolve_cloud_init_for_run_with(&args, &unset_environment())
        .expect("an absent flag pair should resolve");

    assert_eq!(resolved, None);
}

#[test]
fn apply_overrides_rejects_blank_instance_type() {
    let mut request = empty_request();
    let args = RunCommand {
        instance_type: Some(String::from("  ")),
        ..command_with_flags(None, None)
    };

    let err = apply_instance_overrides_with(&mut request, &args, &unset_environment())
        .expect_err("a blank instance type must be rejected");

    assert!(
        matches!(
            err,
            CliError::InvalidOverride {
                field: "--instance-type",
                ..
            }
        ),
        "{err:?}"
    );
}

#[test]
fn apply_overrides_rejects_blank_image() {
    let mut request = empty_request();
    let args = RunCommand {
        image: Some(String::from(" ")),
        ..command_with_flags(None, None)
    };

    let err = apply_instance_overrides_with(&mut request, &args, &unset_environment())
        .expect_err("a blank image must be rejected");

    assert!(
        matches!(
            err,
            CliError::InvalidOverride {
                field: "--image",
                ..
            }
        ),
        "{err:?}"
    );
}

#[test]
fn apply_overrides_resolves_cloud_init_into_the_request() {
    let mut request = empty_request();
    let args = command_with_flags(Some("payload"), None);

    apply_instance_overrides_with(&mut request, &args, &unset_environment())
        .expect("valid overrides should apply");

    assert_eq!(request.cloud_init_user_data.as_deref(), Some("payload"));
}

#[test]
fn apply_overrides_reports_a_cloud_init_failure() {
    let mut request = empty_request();
    let args = command_with_flags(Some("  "), None);

    let err = apply_instance_overrides_with(&mut request, &args, &unset_environment())
        .expect_err("a blank cloud-init payload must be rejected");

    assert!(matches!(err, CliError::InvalidCloudInit(_)), "{err:?}");
}
