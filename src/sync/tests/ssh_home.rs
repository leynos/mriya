//! Tests for how SSH option building handles an unusable `HOME`.
//!
//! Every case injects a `MockEnv`, so no test mutates the process
//! environment. The undecodable-`HOME` cases are exactly the ones that would
//! otherwise need an unsafe environment swap.

use std::ffi::OsString;

use rstest::rstest;

use super::{
    super::*,
    fixtures::{base_config, networking},
};
use crate::test_helpers::{mock_env, mock_env_with_raw};

/// Builds a syncer whose identity file is `identity`.
///
/// Configuration validation is fallible, so the helper propagates the error
/// rather than panicking: each calling test body unwraps, where a failure is
/// that test's verdict and carries its own line.
fn syncer_with_identity(
    identity: &str,
) -> Result<Syncer<crate::test_support::ScriptedRunner>, SyncError> {
    let cfg = SyncConfig {
        ssh_identity_file: Some(String::from(identity)),
        ..base_config()
    };
    Syncer::new(cfg, crate::test_support::ScriptedRunner::new())
}

/// Builds an environment whose `HOME` cannot be decoded.
///
/// One shared constructor keeps the three undecodable-`HOME` cases from
/// drifting into subtly different environments.
fn env_with_undecodable_home() -> mockable::MockEnv {
    mock_env_with_raw(|_| {
        Err(std::env::VarError::NotUnicode(OsString::from(
            "/home/\u{fffd}",
        )))
    })
}

/// The three entry points that expand a `~/` identity: the shared option
/// builder, the `ssh` argument list, and the rsync remote shell. Each is
/// asserted on the message it produces, not only on the variant, because the
/// message is what tells a user the environment, not the key, is at fault.
#[rstest]
#[case::common_options(
    |syncer: &Syncer<crate::test_support::ScriptedRunner>, env: &mockable::MockEnv| {
        syncer.common_ssh_options(22, env).map(|_| ())
    }
)]
#[case::ssh_args(
    |syncer: &Syncer<crate::test_support::ScriptedRunner>, env: &mockable::MockEnv| {
        syncer.build_ssh_args(&networking(), "echo ok", env).map(|_| ())
    }
)]
#[case::remote_shell(
    |syncer: &Syncer<crate::test_support::ScriptedRunner>, env: &mockable::MockEnv| {
        syncer.build_remote_shell(22, env).map(|_| ())
    }
)]
fn an_undecodable_home_reaches_every_expansion_site(
    #[case] run: fn(
        &Syncer<crate::test_support::ScriptedRunner>,
        &mockable::MockEnv,
    ) -> Result<(), SyncError>,
) {
    let syncer = syncer_with_identity("~/keys/id").expect("config should validate");
    let env = env_with_undecodable_home();

    let result = run(&syncer, &env);

    let rendered = match result {
        Err(err @ SyncError::HomeUnavailable { .. }) => err.to_string(),
        other => panic!("an unusable HOME should be reported at this boundary: {other:?}"),
    };
    // The configured file, the cause, and a remedy: without all three a reader
    // would look for a missing key rather than an undecodable environment.
    for expected in [
        "~/keys/id",
        "HOME is set to a value that is not valid UTF-8",
        "configure an absolute ssh_identity_file",
    ] {
        assert!(
            rendered.contains(expected),
            "`{expected}` should appear in the diagnostic: {rendered}"
        );
    }
}

#[rstest]
#[case::absolute("/keys/id_ed25519", "/keys/id_ed25519")]
#[case::expanded("~/.ssh/id_ed25519", "/home/tester/.ssh/id_ed25519")]
fn ssh_options_forward_the_expanded_identity_file(#[case] identity: &str, #[case] expected: &str) {
    let syncer = syncer_with_identity(identity).expect("config should validate");
    let env = mock_env(&[("HOME", "/home/tester")]);

    let args = syncer
        .common_ssh_options(22, &env)
        .expect("the injected HOME is decodable");

    assert!(
        args.contains(&OsString::from(expected)),
        "expected {expected} in {args:?}"
    );
}

#[test]
fn ssh_options_forward_an_unexpanded_tilde_when_home_is_absent() {
    // `ssh` resolves `~` itself when HOME is unset, so passing the path
    // through unchanged is the intended fallback, not a silent failure.
    let syncer = syncer_with_identity("~/.ssh/id_ed25519").expect("config should validate");
    let env = mock_env(&[]);

    let args = syncer
        .common_ssh_options(22, &env)
        .expect("an absent HOME is not an error");

    assert!(args.contains(&OsString::from("~/.ssh/id_ed25519")));
}

#[test]
fn ssh_options_ignore_an_undecodable_home_for_an_absolute_path() {
    let syncer = syncer_with_identity("/keys/id").expect("config should validate");
    let env = env_with_undecodable_home();

    let args = syncer
        .common_ssh_options(22, &env)
        .expect("an absolute path needs no HOME");

    assert!(args.contains(&OsString::from("/keys/id")));
}
