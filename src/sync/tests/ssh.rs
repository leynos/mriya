//! Tests for SSH option construction and identity forwarding.

use rstest::rstest;
use tempfile::TempDir;

use super::{
    super::{util::decode_remote_shell, *},
    fixtures::{base_config, decoded_remote_shell, networking},
};
use crate::{backend::InstanceNetworking, test_support::ScriptedRunner};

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

/// Emits `IdentitiesOnly=yes` only when the setting is enabled, so the default
/// argument list is unchanged.
#[rstest]
#[case(false, false)]
#[case(true, true)]
fn common_ssh_options_toggles_identities_only(
    base_config: SyncConfig,
    #[case] identities_only: bool,
    #[case] expect_flag: bool,
) {
    let cfg = SyncConfig {
        ssh_identities_only: identities_only,
        ..base_config
    };
    let args = ssh_option_strings(cfg).expect("config should validate");
    assert_eq!(
        args.contains(&String::from("IdentitiesOnly=yes")),
        expect_flag,
        "identities_only={identities_only} produced unexpected options: {args:?}"
    );
}

/// The syncer exposes the configured access mode for the orchestrators.
#[rstest]
fn syncer_reports_the_configured_ssh_access_mode(base_config: SyncConfig) {
    let syncer = Syncer::new(
        SyncConfig {
            ssh_access: SshAccessMode::External,
            ..base_config
        },
        ScriptedRunner::new(),
    )
    .expect("config should validate");

    assert_eq!(syncer.ssh_access(), SshAccessMode::External);
}

/// The rsync remote shell carries the identities-only flag when enabled, with
/// the generated key path still delivered as one token.
#[rstest]
fn rsync_remote_shell_includes_identities_only_for_an_ephemeral_key(base_config: SyncConfig) {
    let cfg = SyncConfig {
        ssh_identity_file: Some(String::from("/tmp/mriya key/id_ed25519")),
        ssh_identities_only: true,
        ..base_config
    };
    let syncer = Syncer::new(cfg, ScriptedRunner::new()).expect("config should validate");
    let env = crate::test_helpers::mock_env(&[("HOME", "/home/tester")]);

    let shell = syncer
        .build_remote_shell(22, &env)
        .expect("the injected HOME is decodable");
    let decoded = decode_remote_shell(&shell).expect("the remote shell should parse");

    assert!(
        decoded
            .windows(2)
            .any(|pair| pair.iter().eq(["-o", "IdentitiesOnly=yes"])),
        "the remote shell should pass IdentitiesOnly=yes: {decoded:?}"
    );
    assert!(
        decoded
            .windows(2)
            .any(|pair| pair.iter().eq(["-i", "/tmp/mriya key/id_ed25519"])),
        "the identity path with a space must stay one token: {decoded:?}"
    );
}

/// Ephemeral mode ignores OpenSSH configuration files so a configured
/// `IdentityFile` cannot compete with the generated key.
#[rstest]
fn ephemeral_mode_ignores_openssh_configuration(base_config: SyncConfig) {
    let cfg = SyncConfig {
        ssh_identity_file: Some(String::from("/tmp/mriya-ssh-key/id_ed25519")),
        ssh_identities_only: true,
        ssh_access: SshAccessMode::Ephemeral,
        ..base_config
    };
    let syncer = Syncer::from_prepared(cfg, ScriptedRunner::new()).expect("prepared config");

    let opts = syncer
        .common_ssh_options(
            22,
            &crate::test_helpers::mock_env(&[("HOME", "/home/tester")]),
        )
        .expect("HOME is decodable");
    let args: Vec<String> = opts
        .iter()
        .map(|arg| arg.to_string_lossy().into_owned())
        .collect();

    assert!(
        args.windows(2).any(|pair| pair.iter().eq(["-F", "none"])),
        "ephemeral mode must ignore SSH configuration: {args:?}"
    );
    assert!(
        args.windows(2)
            .any(|pair| pair.iter().eq(["-o", "IdentitiesOnly=yes"])),
        "ephemeral mode must enable IdentitiesOnly: {args:?}"
    );
    assert!(
        args.windows(2)
            .any(|pair| pair.iter().eq(["-i", "/tmp/mriya-ssh-key/id_ed25519"])),
        "the generated identity must be passed: {args:?}"
    );
    assert!(
        !args.iter().any(|arg| arg == "IdentityFile=none"),
        "the generated identity must be the only offered identity: {args:?}"
    );
}

/// An ephemeral syncer without an identity still refuses default identities.
#[rstest]
fn ephemeral_mode_without_identity_disables_default_identities(base_config: SyncConfig) {
    let cfg = SyncConfig {
        ssh_identity_file: None,
        ssh_identities_only: true,
        ssh_access: SshAccessMode::Ephemeral,
        ..base_config
    };
    let syncer = Syncer::from_prepared(cfg, ScriptedRunner::new()).expect("prepared config");

    let opts = syncer
        .common_ssh_options(
            22,
            &crate::test_helpers::mock_env(&[("HOME", "/home/tester")]),
        )
        .expect("HOME is decodable");
    let args: Vec<String> = opts
        .iter()
        .map(|arg| arg.to_string_lossy().into_owned())
        .collect();

    assert!(
        args.windows(2).any(|pair| pair.iter().eq(["-F", "none"])),
        "ephemeral mode must ignore SSH configuration: {args:?}"
    );
    assert!(
        args.windows(2)
            .any(|pair| pair.iter().eq(["-o", "IdentityFile=none"])),
        "ephemeral mode must disable default identities: {args:?}"
    );
}

/// The rsync remote shell receives the same config-ignoring option as direct
/// SSH in ephemeral mode.
#[rstest]
fn ephemeral_remote_shell_ignores_openssh_configuration(base_config: SyncConfig) {
    let cfg = SyncConfig {
        ssh_identity_file: Some(String::from("/tmp/mriya-ssh-key/id_ed25519")),
        ssh_identities_only: true,
        ssh_access: SshAccessMode::Ephemeral,
        ..base_config
    };
    let syncer = Syncer::from_prepared(cfg, ScriptedRunner::new()).expect("prepared config");
    let env = crate::test_helpers::mock_env(&[("HOME", "/home/tester")]);
    let shell = syncer
        .build_remote_shell(22, &env)
        .expect("the injected HOME is decodable");
    let decoded = decode_remote_shell(&shell).expect("the remote shell should parse");

    assert!(
        decoded
            .windows(2)
            .any(|pair| pair.iter().eq(["-F", "none"])),
        "rsync transport must ignore SSH configuration: {decoded:?}"
    );
}

/// Non-ephemeral modes keep their existing argument list, with no `-F`.
#[rstest]
#[case::project_key(SshAccessMode::ProjectKey)]
#[case::external(SshAccessMode::External)]
fn non_ephemeral_modes_keep_openssh_configuration(
    base_config: SyncConfig,
    #[case] mode: SshAccessMode,
) {
    let cfg = SyncConfig {
        ssh_access: mode,
        ..base_config
    };
    let syncer = Syncer::new(cfg, ScriptedRunner::new()).expect("config should validate");
    let opts = syncer
        .common_ssh_options(
            22,
            &crate::test_helpers::mock_env(&[("HOME", "/home/tester")]),
        )
        .expect("HOME is decodable");
    let args: Vec<String> = opts
        .iter()
        .map(|arg| arg.to_string_lossy().into_owned())
        .collect();

    assert!(
        !args.iter().any(|arg| arg == "-F" || arg == "none"),
        "non-ephemeral mode must keep OpenSSH configuration: {args:?}"
    );
}
