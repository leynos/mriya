//! Tests for SSH option construction and identity forwarding.

use rstest::rstest;
use tempfile::TempDir;

use super::{
    super::{util::decode_remote_shell, *},
    fixtures::{base_config, decoded_remote_shell, networking},
};
use crate::{
    backend::InstanceNetworking,
    sync::CacheMountOutcome,
    test_helpers::mock_env,
    test_support::ScriptedRunner,
};

#[rstest]
fn common_ssh_options_includes_identity_flag(
    base_config: SyncConfig,
    networking: InstanceNetworking,
) {
    let cfg = SyncConfig {
        ssh_identity_file: Some(String::from("/path/to/key")),
        ..base_config
    };
    let runner = ScriptedRunner::new();
    runner.push_success();
    let syncer = Syncer::new(cfg, runner).expect("config should validate");
    let env = crate::test_helpers::mock_env(&[("HOME", "/home/tester")]);
    let args = syncer
        .build_ssh_args(&networking, "echo ok", &env)
        .expect("the injected HOME is decodable");
    let args_strs: Vec<String> = args
        .iter()
        .map(|a| a.to_string_lossy().into_owned())
        .collect();

    assert!(
        args_strs.contains(&String::from("-i")),
        "should include -i flag: {args_strs:?}"
    );
    assert!(
        args_strs.contains(&String::from("/path/to/key")),
        "should include key path: {args_strs:?}"
    );
}

#[rstest]
fn rsync_remote_shell_includes_identity_flag(base_config: SyncConfig) {
    let cfg = SyncConfig {
        ssh_identity_file: Some(String::from("/path/to/key")),
        ..base_config
    };
    let runner = ScriptedRunner::new();
    let syncer = Syncer::new(cfg, runner).expect("config should validate");
    let destination = SyncDestination::Remote {
        user: String::from("ubuntu"),
        host: String::from("1.2.3.4"),
        port: 2222,
        path: Utf8PathBuf::from("/remote"),
    };
    let source_dir = TempDir::new().expect("temp dir");
    let source = Utf8PathBuf::from_path_buf(source_dir.path().to_path_buf()).expect("utf8 path");
    let args = syncer
        .build_rsync_args(&source, &destination, &mockable::DefaultEnv)
        .expect("args should build");
    let decoded = decoded_remote_shell(&args);

    assert!(
        decoded
            .windows(2)
            .any(|pair| pair.iter().eq(["-i", "/path/to/key"])),
        "remote shell should pass the identity flag and value in order: {decoded:?}"
    );
}

/// The rsync remote shell delivers the executable and every option as exactly
/// the arguments the direct SSH path passes, even when those values contain
/// spaces and both quote characters.
#[rstest]
fn remote_shell_decodes_to_the_direct_ssh_arguments(base_config: SyncConfig) {
    let cfg = SyncConfig {
        ssh_bin: String::from("/opt/ssh path/it's \"ssh\""),
        ssh_identity_file: Some(String::from("/keys/it's a \"key\"")),
        ssh_known_hosts_file: String::from("/known hosts/it's \"known\""),
        ..base_config
    };
    let syncer = Syncer::new(cfg, ScriptedRunner::new()).expect("config should validate");
    let env = crate::test_helpers::mock_env(&[("HOME", "/home/tester")]);

    let shell = syncer
        .build_remote_shell(22, &env)
        .expect("the injected HOME is decodable");
    let decoded = decode_remote_shell(&shell).expect("the remote shell should parse");

    let mut expected = vec![syncer.config().ssh_bin.clone()];
    expected.extend(
        syncer
            .common_ssh_options(22, &env)
            .expect("the injected HOME is decodable")
            .iter()
            .map(|arg| arg.to_string_lossy().into_owned()),
    );

    assert_eq!(
        decoded, expected,
        "both SSH paths must deliver the same arguments"
    );
}

/// Builds the SSH option strings a `Syncer` emits for the given configuration.
///
/// Kills the `common_ssh_options` survivors tracked in #59. Configuration
/// validation is fallible, so the arrangement propagates rather than panics;
/// only the test body unwraps.
fn ssh_option_strings(cfg: SyncConfig) -> Result<Vec<String>, SyncError> {
    let runner = ScriptedRunner::new();
    let syncer = Syncer::new(cfg, runner)?;
    let env = crate::test_helpers::mock_env(&[("HOME", "/home/tester")]);
    Ok(syncer
        .common_ssh_options(22, &env)?
        .iter()
        .map(|a| a.to_string_lossy().into_owned())
        .collect())
}

/// Emits the opt-out flag only when strict host-key checking is disabled.
#[rstest]
#[case(false, true)]
#[case(true, false)]
fn common_ssh_options_toggles_strict_host_key_checking(
    base_config: SyncConfig,
    #[case] strict: bool,
    #[case] expect_flag: bool,
) {
    let cfg = SyncConfig {
        ssh_strict_host_key_checking: strict,
        ..base_config
    };
    let args = ssh_option_strings(cfg).expect("config should validate");
    assert_eq!(
        args.contains(&String::from("StrictHostKeyChecking=no")),
        expect_flag,
        "strict={strict} produced unexpected options: {args:?}"
    );
}

/// Preserves a configured known-hosts path in the generated SSH options.
#[rstest]
fn common_ssh_options_includes_known_hosts_file_when_set(base_config: SyncConfig) {
    let cfg = SyncConfig {
        ssh_known_hosts_file: String::from("/dev/null"),
        ..base_config
    };
    let args = ssh_option_strings(cfg).expect("config should validate");
    assert!(
        args.contains(&String::from("UserKnownHostsFile=/dev/null")),
        "expected known-hosts option: {args:?}"
    );
}

/// Omits the known-hosts option when its configured path is blank.
#[rstest]
#[case("")]
#[case("   ")]
fn common_ssh_options_omits_blank_known_hosts_file(
    base_config: SyncConfig,
    #[case] known_hosts: &str,
) {
    let cfg = SyncConfig {
        ssh_known_hosts_file: String::from(known_hosts),
        ..base_config
    };
    let args = ssh_option_strings(cfg).expect("config should validate");
    assert!(
        !args
            .iter()
            .any(|arg| arg.starts_with("UserKnownHostsFile=")),
        "blank known-hosts path must not emit an option: {args:?}"
    );
}

/// Keepalive defaults live in the generated config, not in command-line
/// options, because `-o` would override the user's `~/.ssh/config`.
#[rstest]
fn common_ssh_options_reference_the_generated_config_instead_of_keepalive_options(
    base_config: SyncConfig,
) {
    let runner = ScriptedRunner::new();
    let syncer = Syncer::new(base_config, runner).expect("config should validate");
    let env = crate::test_helpers::mock_env(&[("HOME", "/home/tester")]);
    let args: Vec<String> = syncer
        .common_ssh_options(22, &env)
        .expect("the injected HOME is decodable")
        .iter()
        .map(|arg| arg.to_string_lossy().into_owned())
        .collect();

    assert_eq!(
        args.first().map(String::as_str),
        Some("-F"),
        "the generated SSH config must be the first option: {args:?}"
    );
    assert_eq!(
        args.get(1).map(String::as_str),
        Some(syncer.ssh_config_path().as_str()),
        "the generated config path follows -F: {args:?}"
    );
    assert!(
        !args
            .iter()
            .any(|argument| argument.starts_with("ServerAliveInterval=")),
        "keepalive defaults must not be command-line options: {args:?}"
    );
    assert!(
        !args
            .iter()
            .any(|argument| argument.starts_with("ServerAliveCountMax=")),
        "keepalive defaults must not be command-line options: {args:?}"
    );
}

/// Collection SSH commands carry the collection timeout and the deadline.
#[rstest]
fn collection_ssh_commands_are_bounded_and_carry_the_connect_timeout(
    base_config: SyncConfig,
    networking: InstanceNetworking,
) {
    let runner = ScriptedRunner::new();
    runner.push_success();
    let syncer = Syncer::new(base_config, runner.clone()).expect("config should validate");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);

    syncer
        .run_collection_command_until_with_env(
            &networking,
            &super::super::CollectionWorkspaceCommand {
                command: "find ./results -type f",
                deadline,
                root_identity: None,
            },
            &mockable::DefaultEnv,
        )
        .expect("the scripted call succeeds");

    assert_eq!(runner.deadlines(), vec![deadline]);
    let invocation = runner
        .invocations()
        .into_iter()
        .next()
        .expect("one SSH call");
    let command = invocation.command_string();
    let ssh_config_option = format!("-F {}", syncer.ssh_config_path());
    for fragment in [
        ssh_config_option.as_str(),
        "ConnectTimeout=15",
        "root=/remote/path;",
        "[ -L \"$root\" ]",
        "cd /proc/self/fd/9 || exit 1; cd . || exit 1; find ./results -type f",
    ] {
        assert!(
            command.contains(fragment),
            "expected `{fragment}` in {command}"
        );
    }
}

/// Digest commands carry the collection connection timeout and an explicit
/// deadline, so a guest hash blocked on a filesystem is bounded locally.
#[rstest]
fn collection_digest_commands_are_bounded_and_carry_the_connect_timeout(
    base_config: SyncConfig,
    networking: InstanceNetworking,
) {
    let runner = ScriptedRunner::new();
    runner.push_success();
    let syncer = Syncer::new(base_config, runner.clone()).expect("config should validate");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);

    syncer
        .run_collection_command_until_with_env(
            &networking,
            &super::super::CollectionWorkspaceCommand {
                command: "find . -type f",
                deadline,
                root_identity: None,
            },
            &mockable::DefaultEnv,
        )
        .expect("the scripted call succeeds");

    assert_eq!(
        runner.deadlines(),
        vec![deadline],
        "the digest deadline must reach the bounded runner"
    );
    let invocation = runner
        .invocations()
        .into_iter()
        .next()
        .expect("one SSH call");
    let command = invocation.command_string();
    let ssh_config_option = format!("-F {}", syncer.ssh_config_path());
    for fragment in [
        ssh_config_option.as_str(),
        "ConnectTimeout=15",
        "root=/remote/path;",
        "[ -L \"$root\" ]",
        "cd /proc/self/fd/9 || exit 1; cd . || exit 1; find . -type f",
    ] {
        assert!(
            command.contains(fragment),
            "expected `{fragment}` in {command}"
        );
    }
}

/// The mount call expands a `~/` identity through the injected `HOME`.
#[rstest]
fn mount_cache_reads_home_from_the_injected_environment(
    base_config: SyncConfig,
    networking: InstanceNetworking,
) {
    let runner = ScriptedRunner::new();
    runner.push_success();
    let config = SyncConfig {
        ssh_identity_file: Some(String::from("~/.ssh/id_ed25519")),
        ..base_config
    };
    let syncer = Syncer::new(config, runner.clone()).expect("config should validate");
    let env = mock_env(&[("HOME", "/home/tester")]);

    let outcome = syncer
        .mount_cache(&networking, &env)
        .expect("the scripted mount succeeds");

    assert!(matches!(outcome, CacheMountOutcome::Mounted));
    let invocation = runner
        .invocations()
        .into_iter()
        .next()
        .expect("the mount makes one SSH call");
    let command = invocation.command_string();
    assert!(
        command.contains("/home/tester/.ssh/id_ed25519"),
        "the injected HOME must expand the identity: {command}"
    );
}
