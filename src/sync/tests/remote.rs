//! Tests for remote command wrapping and cache routing.

use std::ffi::OsString;

use rstest::rstest;

use super::{
    super::*,
    fixtures::{base_config, networking},
};
use crate::{backend::InstanceNetworking, test_support::ScriptedRunner};

const CACHE_ROUTING_VARS: &[&str] = &[
    "CARGO_HOME=",
    "RUSTUP_HOME=",
    "CARGO_TARGET_DIR=",
    "GOMODCACHE=",
    "GOCACHE=",
    "PIP_CACHE_DIR=",
    "npm_config_cache=",
    "YARN_CACHE_FOLDER=",
    "PNPM_STORE_PATH=",
];

fn run_remote_with_fake_output(
    cfg: SyncConfig,
    networking: &InstanceNetworking,
    script: impl Fn(&ScriptedRunner),
) -> Result<(ScriptedRunner, RemoteCommandOutput), SyncError> {
    let runner = ScriptedRunner::new();
    script(&runner);
    // Arranging state is fallible and this helper already reports failure, so
    // it propagates rather than panicking: the caller is a test body, where a
    // failure is the verdict and carries the test's own line.
    let syncer = Syncer::new(cfg, runner.clone())?;
    let output = syncer.run_remote(networking, "echo ok")?;
    Ok((runner, output))
}

#[rstest]
#[case(0, "")]
#[case(7, "")]
fn run_remote_propagates_verified_exit_codes(
    base_config: SyncConfig,
    networking: InstanceNetworking,
    #[case] exit_code: i32,
    #[case] expected_stdout: &str,
) {
    let (runner, output) = run_remote_with_fake_output(base_config, &networking, |runner| {
        runner.push_exit_code(exit_code);
    })
    .expect("run_remote should verify a pushed exit code");

    assert_eq!(output.exit_code, Some(exit_code));
    assert_eq!(output.stdout, expected_stdout);

    let invocations = runner.invocations();
    assert_eq!(invocations.len(), 1, "expected a single ssh invocation");
    let invocation = invocations
        .first()
        .expect("expected a single invocation to exist");
    let command = invocation.command_string();
    assert!(
        command.contains("cd /remote/path && echo ok"),
        "expected remote command to change directory, got: {command}"
    );
    for fragment in ["mountpoint -q /mriya", "export CARGO_HOME=/mriya/cargo"] {
        assert!(
            command.contains(fragment),
            "expected invocation to include '{fragment}', got: {command}"
        );
    }
}

#[rstest]
fn run_remote_cd_prefixes_remote_path(base_config: SyncConfig) {
    let cfg = SyncConfig {
        route_build_caches: false,
        ..base_config
    };
    let runner = ScriptedRunner::new();
    runner.push_success();
    let syncer = Syncer::new(cfg, runner.clone()).expect("config should validate");
    let _ = syncer
        .run_remote(&networking(), "cargo test")
        .expect("run_remote should succeed");

    let invocations = runner.invocations();
    assert_eq!(invocations.len(), 1, "expected a single ssh invocation");
    let invocation = invocations
        .first()
        .expect("expected a single invocation to exist");
    let command = invocation.command_string();
    assert!(
        command.contains("cd /remote/path && cargo test"),
        "expected remote command to change directory, got: {command}"
    );
    for var in CACHE_ROUTING_VARS {
        assert!(
            !command.contains(var),
            "expected invocation to avoid cache routing var '{var}', got: {command}"
        );
    }
}

#[rstest]
fn build_remote_command_routes_cargo_caches_when_volume_is_mounted(base_config: SyncConfig) {
    let runner = ScriptedRunner::new();
    let syncer = Syncer::new(base_config, runner).expect("config should validate");

    let command = syncer.build_remote_command("cargo test");
    assert!(
        command.contains("mountpoint -q /mriya"),
        "expected mountpoint guard, got: {command}"
    );
    for required in [
        "export CARGO_HOME=/mriya/cargo",
        "export RUSTUP_HOME=/mriya/rustup",
        "export CARGO_TARGET_DIR=/mriya/target",
        "export GOMODCACHE=/mriya/go/pkg/mod",
        "export GOCACHE=/mriya/go/build-cache",
        "export PIP_CACHE_DIR=/mriya/pip/cache",
        "export npm_config_cache=/mriya/npm/cache",
        "export YARN_CACHE_FOLDER=/mriya/yarn/cache",
        "export PNPM_STORE_PATH=/mriya/pnpm/store",
    ] {
        assert!(
            command.contains(required),
            "expected export '{required}', got: {command}"
        );
    }
}

#[rstest]
fn run_remote_invokes_ssh_with_wrapped_command(
    base_config: SyncConfig,
    networking: InstanceNetworking,
) {
    let runner = ScriptedRunner::new();
    runner.push_success();
    let syncer = Syncer::new(base_config, runner.clone()).expect("config should validate");

    let remote_command = "echo ok";
    let expected_wrapped = syncer.build_remote_command(remote_command);
    let _ = syncer
        .run_remote(&networking, remote_command)
        .expect("run_remote should succeed");

    let invocations = runner.invocations();
    assert_eq!(invocations.len(), 1, "expected a single ssh invocation");
    let invocation = invocations
        .first()
        .expect("expected a single invocation to exist");
    assert_eq!(
        invocation.program, "ssh",
        "expected ssh binary invocation, got: {invocation:?}"
    );
    let payload = invocation
        .args
        .last()
        .and_then(|arg| arg.to_str())
        .expect("the last ssh argument is UTF-8");
    assert!(
        payload.starts_with("sh -c "),
        "the workload must run in a child shell: {payload}"
    );
    assert!(
        payload.contains(&expected_wrapped),
        "expected the completion wrapper to carry the wrapped remote command: {payload}"
    );
    assert!(
        payload.contains("__MRIYA_COMPLETION__:"),
        "the wrapper must emit a completion record: {payload}"
    );

    let command = invocation.command_string();
    assert!(
        command.contains(&expected_wrapped),
        "expected invocation to contain the wrapped remote command, got: {command}"
    );
}

#[rstest]
fn build_remote_command_can_disable_cache_routing(base_config: SyncConfig) {
    let cfg = SyncConfig {
        route_build_caches: false,
        ..base_config
    };
    let runner = ScriptedRunner::new();
    let syncer = Syncer::new(cfg, runner).expect("config should validate");
    let command = syncer.build_remote_command("cargo test");
    for var in CACHE_ROUTING_VARS {
        assert!(
            !command.contains(var),
            "expected cache routing var '{var}' to be absent, got: {command}"
        );
    }
}

#[rstest]
fn build_remote_command_escapes_volume_mount_path_with_spaces(base_config: SyncConfig) {
    let cfg = SyncConfig {
        volume_mount_path: String::from("/mnt/mriya cache"),
        ..base_config
    };
    let runner = ScriptedRunner::new();
    let syncer = Syncer::new(cfg, runner).expect("config should validate");
    let command = syncer.build_remote_command("cargo test");
    assert!(
        command.contains("mountpoint -q '/mnt/mriya cache'"),
        "expected mount path to be shell escaped, got: {command}"
    );
    assert!(
        command.contains("export CARGO_HOME='/mnt/mriya cache/cargo'"),
        "expected export values to be shell escaped, got: {command}"
    );
}

#[rstest]
fn build_ssh_args_uses_wrapped_command_verbatim(
    base_config: SyncConfig,
    networking: InstanceNetworking,
) {
    let runner = ScriptedRunner::new();
    runner.push_success();
    let syncer = Syncer::new(base_config, runner).expect("config should validate");
    let wrapped = syncer.build_remote_command("echo ok");
    let env = crate::test_helpers::mock_env(&[("HOME", "/home/tester")]);
    let args = syncer
        .build_ssh_args(&networking, &wrapped, &env)
        .expect("the injected HOME is decodable");

    assert_eq!(
        args.last(),
        Some(&OsString::from(wrapped.clone())),
        "ssh args should forward the already wrapped remote command"
    );
}

#[rstest]
fn run_remote_raw_avoids_wrapping(base_config: SyncConfig, networking: InstanceNetworking) {
    let runner = ScriptedRunner::new();
    runner.push_success();
    let syncer = Syncer::new(base_config, runner.clone()).expect("config should validate");
    let command = "sudo mkfs.ext4 -F /dev/vdb";
    let _ = syncer
        .run_remote_raw(&networking, command)
        .expect("run_remote_raw should succeed");

    let invocations = runner.invocations();
    assert_eq!(invocations.len(), 1, "expected a single ssh invocation");
    let invocation = invocations
        .first()
        .expect("expected a single invocation to exist");
    let rendered = invocation.command_string();
    assert!(
        rendered.contains(command),
        "expected raw command to be passed through, got: {rendered}"
    );
    assert!(
        !rendered.contains("cd /remote/path"),
        "expected no directory change wrapper, got: {rendered}"
    );
    assert!(
        !rendered.contains("mountpoint -q /mriya"),
        "expected no cache routing preamble, got: {rendered}"
    );
}

#[rstest]
fn mount_cache_command_reports_an_existing_mount_as_success(base_config: SyncConfig) {
    let command = mount_cache_command(&base_config);

    for fragment in [
        "if mountpoint -q /mriya 2>/dev/null; then status=0; else",
        "sudo mkdir -p /mriya",
        "sudo mount /dev/vdb /mriya",
        concat!(
            "if mountpoint -q /mriya 2>/dev/null; then status=0; ",
            "elif [ \"$status\" -eq 0 ]; then status=1; fi; fi"
        ),
        "if [ \"$status\" -eq 255 ]; then exit 1; fi",
        "exit \"$status\"",
    ] {
        assert!(
            command.contains(fragment),
            "expected '{fragment}' in {command}"
        );
    }
    assert!(
        !command.contains("sudo mount /dev/vdb /mriya 2>/dev/null"),
        "mount stderr must reach the caller: {command}"
    );
}

#[rstest]
fn mount_cache_command_creates_directories_on_either_successful_path(base_config: SyncConfig) {
    let command = mount_cache_command(&base_config);

    assert!(
        command.contains(concat!(
            "if mountpoint -q /mriya 2>/dev/null; then status=0; ",
            "elif [ \"$status\" -eq 0 ]; then status=1; fi; fi;"
        )),
        "a successful mount that leaves the path unmounted must report failure: {command}"
    );
    assert!(
        command.contains("if [ \"$status\" -eq 0 ]; then sudo mkdir -p"),
        "directory creation must follow the status check, so an already-mounted \
         path still receives its directories: {command}"
    );
    for subdir in CACHE_SUBDIRECTORIES {
        let expected = format!("/mriya/{subdir}");
        assert!(
            command.contains(&expected),
            "expected '{expected}' in {command}"
        );
    }
}

#[rstest]
fn mount_cache_command_can_skip_directory_creation(base_config: SyncConfig) {
    let cfg = SyncConfig {
        create_cache_directories: false,
        ..base_config
    };
    let command = mount_cache_command(&cfg);

    assert!(
        !command.contains("/mriya/cargo"),
        "no cache subdirectory may be created: {command}"
    );
    assert!(
        command.contains("exit \"$status\""),
        "the mount status must still be reported: {command}"
    );
}

#[rstest]
fn mount_cache_command_escapes_the_mount_path(base_config: SyncConfig) {
    let cfg = SyncConfig {
        volume_mount_path: String::from("/mnt/mriya cache"),
        ..base_config
    };
    let command = mount_cache_command(&cfg);

    assert!(
        command.contains("mountpoint -q '/mnt/mriya cache'"),
        "the mount path must be shell escaped: {command}"
    );
    assert!(
        command.contains("sudo mount /dev/vdb '/mnt/mriya cache'"),
        "the mount target must be shell escaped: {command}"
    );
}

// Tests for create_cache_directories_command

#[test]
fn create_cache_directories_command_includes_all_subdirectories() {
    use super::super::CACHE_SUBDIRECTORIES;

    let cmd = create_cache_directories_command("/mriya");

    // Verify all expected subdirectories are present using the production constant
    for subdir in CACHE_SUBDIRECTORIES {
        let expected = format!("/mriya/{subdir}");
        assert!(
            cmd.contains(&expected),
            "expected '{expected}' to be in command, got: {cmd}"
        );
    }

    // Verify it uses sudo mkdir -p for idempotency (sudo required because
    // the mount point is root-owned after mounting)
    assert!(
        cmd.starts_with("sudo mkdir -p "),
        "expected sudo mkdir -p prefix, got: {cmd}"
    );

    // Verify graceful failure
    assert!(
        cmd.ends_with("2>/dev/null || true"),
        "expected graceful failure suffix, got: {cmd}"
    );
}

#[test]
fn create_cache_directories_command_escapes_special_characters() {
    let cmd = create_cache_directories_command("/mnt/mriya cache");

    // Verify the full path is properly escaped (each complete path is escaped,
    // so the result is `'/mnt/mriya cache/cargo'` not `'/mnt/mriya cache'/cargo`)
    assert!(
        cmd.contains("'/mnt/mriya cache/cargo'"),
        "expected properly escaped full path, got: {cmd}"
    );
}
