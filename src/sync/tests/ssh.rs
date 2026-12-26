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

/// A boolean SSH option that `common_ssh_options` toggles by configuration.
#[derive(Clone, Copy, Debug)]
enum SshOptionToggle {
    /// `StrictHostKeyChecking=no` follows `ssh_strict_host_key_checking`.
    StrictHostKeyChecking,
    /// `IdentitiesOnly=yes` follows `ssh_identities_only`.
    IdentitiesOnly,
}

impl SshOptionToggle {
    /// Applies `enabled` to the matching configuration field.
    fn apply(self, cfg: &mut SyncConfig, enabled: bool) {
        match self {
            Self::StrictHostKeyChecking => cfg.ssh_strict_host_key_checking = enabled,
            Self::IdentitiesOnly => cfg.ssh_identities_only = enabled,
        }
    }

    /// Returns the option name emitted when the toggle is enabled.
    fn option(self) -> &'static str {
        match self {
            Self::StrictHostKeyChecking => "StrictHostKeyChecking=no",
            Self::IdentitiesOnly => "IdentitiesOnly=yes",
        }
    }
}

/// Emits each toggled option only when its setting is enabled, so the default
/// argument list is unchanged.
#[rstest]
#[case::strict_host_key_checking(SshOptionToggle::StrictHostKeyChecking, false, true)]
#[case::strict_host_key_checking_on(SshOptionToggle::StrictHostKeyChecking, true, false)]
#[case::identities_only(SshOptionToggle::IdentitiesOnly, false, false)]
#[case::identities_only_on(SshOptionToggle::IdentitiesOnly, true, true)]
fn common_ssh_options_toggles_flags(
    base_config: SyncConfig,
    #[case] toggle: SshOptionToggle,
    #[case] enabled: bool,
    #[case] expect_flag: bool,
) {
    let mut cfg = base_config;
    toggle.apply(&mut cfg, enabled);
    let args = ssh_option_strings(cfg).expect("config should validate");
    assert_eq!(
        args.contains(&String::from(toggle.option())),
        expect_flag,
        "{}={enabled} produced unexpected options: {args:?}",
        toggle.option()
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
            ssh_access: SshAccessSetting::External,
            ..base_config
        },
        ScriptedRunner::new(),
    )
    .expect("config should validate");

    assert_eq!(
        syncer.ssh_access(),
        crate::ssh_access::SshAccessMode::External
    );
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
