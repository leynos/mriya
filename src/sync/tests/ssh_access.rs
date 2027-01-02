//! Tests for SSH access-mode identity isolation.

use rstest::rstest;

use super::{
    super::{SshAccessSetting, Syncer},
    fixtures::base_config,
};
use crate::{
    sync::{SyncConfig, util::decode_remote_shell},
    test_support::ScriptedRunner,
};

/// Returns a syncer prepared for an ephemeral run.
fn ephemeral_syncer(
    base_config: SyncConfig,
    identity_file: Option<&str>,
) -> Syncer<ScriptedRunner> {
    let cfg = SyncConfig {
        ssh_identity_file: identity_file.map(str::to_owned),
        ssh_identities_only: true,
        ssh_access: SshAccessSetting::Ephemeral,
        ..base_config
    };
    Syncer::from_prepared(cfg, ScriptedRunner::new()).expect("prepared config")
}

/// Returns the options a syncer emits for the fixture home.
fn options_for(syncer: &Syncer<ScriptedRunner>) -> Vec<String> {
    syncer
        .common_ssh_options(
            22,
            &crate::test_helpers::mock_env(&[("HOME", "/home/tester")]),
        )
        .expect("HOME is decodable")
        .iter()
        .map(|arg| arg.to_string_lossy().into_owned())
        .collect()
}

/// Ephemeral mode ignores OpenSSH configuration files so a configured
/// `IdentityFile` cannot compete with the generated key.
#[rstest]
fn ephemeral_mode_ignores_openssh_configuration(base_config: SyncConfig) {
    let syncer = ephemeral_syncer(base_config, Some("/tmp/mriya-ssh-key/id_ed25519"));
    let args = options_for(&syncer);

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
    let syncer = ephemeral_syncer(base_config, None);
    let args = options_for(&syncer);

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
    let syncer = ephemeral_syncer(base_config, Some("/tmp/mriya-ssh-key/id_ed25519"));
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
#[case::project_key(SshAccessSetting::ProjectKey)]
#[case::external(SshAccessSetting::External)]
fn non_ephemeral_modes_keep_openssh_configuration(
    base_config: SyncConfig,
    #[case] mode: SshAccessSetting,
) {
    let cfg = SyncConfig {
        ssh_access: mode,
        ..base_config
    };
    let syncer = Syncer::new(cfg, ScriptedRunner::new()).expect("config should validate");
    let args = options_for(&syncer);

    assert!(
        !args.iter().any(|arg| arg == "-F" || arg == "none"),
        "non-ephemeral mode must keep OpenSSH configuration: {args:?}"
    );
}
