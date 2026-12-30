//! Configuration-level tests for SSH option precedence and include semantics.
//!
//! These tests run the real `ssh -G` against the generated configuration, so
//! OpenSSH itself establishes option precedence and include resolution. A
//! temporary system tree exercises relative system includes, and an isolated
//! account home exposes a `HOME` that differs from the account home.

#![cfg(unix)]

use cap_std::{ambient_authority, fs::PermissionsExt as _, fs_utf8::Dir};
use rstest::rstest;

use super::{
    super::{SyncError, Syncer},
    fixtures::base_config,
    ssh_config_support::{
        FakeHome,
        FakeSystem,
        account_home_directory,
        ensure,
        generated_for,
        option_value,
        ssh_effective_config_from_args,
        ssh_effective_config_with_debug,
        ssh_effective_config_with_env,
        user_config_path,
    },
};
use crate::{sync::SyncConfig, test_support::ScriptedRunner};

/// A user's keepalive settings override Mriya's defaults.
#[rstest]
fn a_user_keepalive_setting_overrides_the_mriya_defaults() -> Result<(), String> {
    let home = FakeHome::with_user_config(
        "Host *\n  ServerAliveInterval 77\n  ServerAliveCountMax 9\n  BatchMode no\n",
    )?;
    let user_path = user_config_path(&home);
    let system = FakeSystem::empty()?;
    let generated = generated_for(&system, Some(&user_path))?;
    let args = vec![
        std::ffi::OsString::from("-F"),
        std::ffi::OsString::from(generated.path().as_str()),
        std::ffi::OsString::from("-o"),
        std::ffi::OsString::from("BatchMode=yes"),
    ];

    let rendered = ssh_effective_config_from_args(&args)?;

    ensure(
        option_value(&rendered, "serveraliveinterval").as_deref() == Some("77")
            && option_value(&rendered, "serveralivecountmax").as_deref() == Some("9")
            && option_value(&rendered, "batchmode").as_deref() == Some("yes"),
        format!("the user values and command-line override must apply: {rendered}"),
    )
}

/// Missing keepalive values fall back to Mriya's defaults.
#[rstest]
fn no_user_keepalive_settings_use_the_mriya_defaults() -> Result<(), String> {
    let home = FakeHome::with_user_config("Host *\n  IdentitiesOnly yes\n")?;
    let system = FakeSystem::empty()?;
    let generated = generated_for(&system, Some(&user_config_path(&home)))?;
    let args = vec![
        std::ffi::OsString::from("-F"),
        std::ffi::OsString::from(generated.path().as_str()),
    ];
    let rendered = ssh_effective_config_from_args(&args)?;
    ensure(
        option_value(&rendered, "serveraliveinterval").as_deref() == Some("15")
            && option_value(&rendered, "serveralivecountmax").as_deref() == Some("4"),
        format!("the fallback keepalives must apply: {rendered}"),
    )
}

/// A partial user setting keeps the default for the unset value.
#[rstest]
fn a_partial_user_keepalive_setting_keeps_the_other_default() -> Result<(), String> {
    let home = FakeHome::with_user_config("Host *\n  ServerAliveInterval 33\n")?;
    let system = FakeSystem::empty()?;
    let generated = generated_for(&system, Some(&user_config_path(&home)))?;
    let args = vec![
        std::ffi::OsString::from("-F"),
        std::ffi::OsString::from(generated.path().as_str()),
    ];
    let rendered = ssh_effective_config_from_args(&args)?;
    ensure(
        option_value(&rendered, "serveraliveinterval").as_deref() == Some("33")
            && option_value(&rendered, "serveralivecountmax").as_deref() == Some("4"),
        format!("the user interval and fallback count must apply: {rendered}"),
    )
}

/// The generated tree is private and removed with the syncer.
#[rstest]
fn the_generated_config_is_private_and_removed_with_the_syncer() -> Result<(), String> {
    let config = SyncConfig {
        ssh_identity_file: None,
        ..base_config()
    };
    let syncer =
        Syncer::new(config, ScriptedRunner::new()).map_err(|error: SyncError| error.to_string())?;
    let path = syncer.ssh_config_path().to_path_buf();
    let root = path.parent().expect("the generated config has a parent");
    let parent = root.parent().expect("the generated tree has a parent");
    let dir = Dir::open_ambient_dir(parent, ambient_authority())
        .map_err(|error| format!("opening the config directory: {error}"))?;
    let file_name = path.file_name().expect("the generated config has a name");
    let tree_name = root.file_name().expect("the generated tree has a name");
    let tree_metadata = dir
        .metadata(tree_name)
        .map_err(|error| format!("reading the tree metadata: {error}"))?;
    ensure(
        tree_metadata.permissions().mode() & 0o777 == 0o700,
        "the generated tree must be owner-only",
    )?;
    let tree = Dir::open_ambient_dir(root, ambient_authority())
        .map_err(|error| format!("opening the config tree: {error}"))?;
    let metadata = tree
        .metadata(file_name)
        .map_err(|error| format!("reading the config metadata: {error}"))?;
    ensure(
        metadata.permissions().mode() & 0o777 == 0o600,
        "the generated config must not be group- or world-readable",
    )?;

    drop(syncer);

    ensure(
        !path.exists() && !root.exists(),
        format!("dropping the syncer must remove its generated tree: {root}"),
    )?;
    Ok(())
}

/// The generated file includes the account user config and system config
/// before the fallback.
#[rstest]
fn the_generated_config_includes_account_user_and_system_files_before_the_fallback()
-> Result<(), String> {
    let config = SyncConfig {
        ssh_identity_file: None,
        ..base_config()
    };
    let syncer =
        Syncer::new(config, ScriptedRunner::new()).map_err(|error: SyncError| error.to_string())?;
    let path = syncer.ssh_config_path();
    let parent = path.parent().expect("the generated config has a parent");
    let dir = Dir::open_ambient_dir(parent, ambient_authority())
        .map_err(|error| format!("opening the config directory: {error}"))?;
    let contents = dir
        .read_to_string(path.file_name().expect("the generated config has a name"))
        .map_err(|error| format!("reading the generated config: {error}"))?;

    let user = contents.find("Include \"%d/.ssh/config\"").ok_or_else(|| {
        format!("the generated config must include the account config: {contents}")
    })?;
    let system = contents
        .match_indices("Include \"")
        .nth(1)
        .map(|(index, _)| index)
        .ok_or_else(|| {
            format!("the generated config must include the copied system config: {contents}")
        })?;
    let fallback = contents
        .find("Host *")
        .ok_or_else(|| format!("the generated config must have a fallback block: {contents}"))?;
    ensure(
        user < system && system < fallback,
        format!("the account and system includes must precede the fallback: {contents}"),
    )?;
    Ok(())
}

/// The generated config resolves `%d` to the account home even when `HOME`
/// names a decoy configuration, matching ordinary OpenSSH lookup.
#[rstest]
fn account_home_wins_over_a_differing_home() -> Result<(), String> {
    let account_home = account_home_directory()?;
    let decoy =
        FakeHome::with_user_config("Host *\n  ServerAliveInterval 88\n  ServerAliveCountMax 8\n")?;
    let system = FakeSystem::empty()?;
    let generated = generated_for(&system, None)?;
    let args = vec![
        std::ffi::OsString::from("-F"),
        std::ffi::OsString::from(generated.path().as_str()),
    ];

    let rendered = ssh_effective_config_with_debug(&args, &decoy.path)?;
    let expected_include = format!("{account_home}/.ssh/config");
    ensure(
        rendered.contains(&expected_include),
        format!(
            "the generated config must resolve `%d` to the account home `{account_home}`: {rendered}"
        ),
    )?;
    ensure(
        !rendered.contains(&format!("{}/.ssh/config", decoy.path)),
        format!("the decoy HOME config must not be loaded: {rendered}"),
    )?;
    ensure(
        option_value(&rendered, "serveraliveinterval").as_deref() != Some("88")
            && option_value(&rendered, "serveralivecountmax").as_deref() != Some("8"),
        format!("the decoy HOME values must not apply: {rendered}"),
    )?;
    Ok(())
}

/// A relative include inside a system configuration file resolves against the
/// system base, not the user's `~/.ssh`.
#[rstest]
fn relative_system_include_resolves_against_the_system_base() -> Result<(), String> {
    let user = FakeHome::with_user_config("Host *\n  IdentitiesOnly yes\n")?;
    let system = FakeSystem::empty()?;
    system.write(
        "ssh_config",
        "Include ssh_config.d/keepalive.conf\nServerAliveInterval 15\n",
    )?;
    system.write("ssh_config.d/keepalive.conf", "ServerAliveInterval 44\n")?;
    let generated = generated_for(&system, Some(&user_config_path(&user)))?;
    let args = vec![
        std::ffi::OsString::from("-F"),
        std::ffi::OsString::from(generated.path().as_str()),
    ];

    let rendered = ssh_effective_config_from_args(&args)?;

    ensure(
        option_value(&rendered, "serveraliveinterval").as_deref() == Some("44"),
        format!("the relative system include must be loaded: {rendered}"),
    )?;
    let copied = generated.path().parent().expect("tree root");
    let tree = Dir::open_ambient_dir(copied, ambient_authority())
        .map_err(|error| format!("opening the generated tree: {error}"))?;
    let has_copy = tree
        .entries()
        .map_err(|error| format!("reading the generated tree: {error}"))?
        .filter_map(Result::ok)
        .any(|entry| {
            entry.file_name().is_ok_and(|name| {
                std::path::Path::new(&name)
                    .extension()
                    .is_some_and(|ext| ext.eq_ignore_ascii_case("conf"))
            })
        });
    ensure(
        has_copy,
        "the generated tree must contain the rewritten include",
    )?;
    Ok(())
}

/// A relative system include carrying a `%h` token still resolves against the
/// system base after OpenSSH expands the token.
#[rstest]
fn relative_system_include_with_a_token_resolves_against_the_system_base() -> Result<(), String> {
    let user = FakeHome::with_user_config("Host *\n  IdentitiesOnly yes\n")?;
    let system = FakeSystem::empty()?;
    system.write(
        "ssh_config",
        "Include ssh_config.d/%h.conf\nServerAliveInterval 15\n",
    )?;
    system.write(
        "ssh_config.d/mriya-precedence.invalid.conf",
        "ServerAliveInterval 55\n",
    )?;
    let generated = generated_for(&system, Some(&user_config_path(&user)))?;
    let args = vec![
        std::ffi::OsString::from("-F"),
        std::ffi::OsString::from(generated.path().as_str()),
    ];

    let rendered = ssh_effective_config_from_args(&args)?;

    ensure(
        option_value(&rendered, "serveraliveinterval").as_deref() == Some("55"),
        format!(
            "a token-bearing relative system include must resolve under the system base: {rendered}"
        ),
    )
}

/// A relative system include carrying an environment reference resolves
/// against the system base after OpenSSH expands the variable.
#[rstest]
fn relative_system_include_with_an_environment_reference_resolves_against_the_system_base()
-> Result<(), String> {
    let user = FakeHome::with_user_config("Host *\n  IdentitiesOnly yes\n")?;
    let system = FakeSystem::empty()?;
    system.write(
        "ssh_config",
        "Include ssh_config.d/${MRIYA_SSH_INCLUDE_STEM}.conf\nServerAliveInterval 15\n",
    )?;
    system.write("ssh_config.d/env-setting.conf", "ServerAliveInterval 66\n")?;
    let generated = generated_for(&system, Some(&user_config_path(&user)))?;
    let args = vec![
        std::ffi::OsString::from("-F"),
        std::ffi::OsString::from(generated.path().as_str()),
    ];

    let rendered =
        ssh_effective_config_with_env(&args, &[("MRIYA_SSH_INCLUDE_STEM", "env-setting")])?;

    ensure(
        option_value(&rendered, "serveraliveinterval").as_deref() == Some("66"),
        format!(
            "the env-bearing relative system include must resolve under the system base: {rendered}"
        ),
    )
}
