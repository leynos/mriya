//! Token and environment expansion tests for system SSH includes.
//!
//! These tests run the real `ssh -G` against generated configurations to prove
//! runtime token expansion, absolute environment expansion and nested relative
//! include semantics under the system base.

#![cfg(unix)]

use camino::Utf8PathBuf;
use cap_std::{ambient_authority, fs_utf8::Dir};
use rstest::rstest;

use super::ssh_config_support::{
    FakeHome,
    FakeSystem,
    ensure,
    generated_for,
    generated_for_env,
    option_value,
    ssh_effective_config_for_host,
    ssh_effective_config_from_args,
    ssh_effective_config_with_env,
    user_config_path,
};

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

/// An absolute environment expansion in a system include is not prefixed
/// with the system base, and the included file's relative includes are
/// rewritten with system semantics.
#[rstest]
fn absolute_environment_include_resolves_without_the_system_base_prefix() -> Result<(), String> {
    let user = FakeHome::with_user_config("Host *\n  IdentitiesOnly yes\n")?;
    let system = FakeSystem::empty()?;
    let external = tempfile::TempDir::new()
        .map_err(|error| format!("creating the external include tree: {error}"))?;
    let external_root = Utf8PathBuf::from_path_buf(external.path().to_path_buf())
        .map_err(|path| format!("external tree is not UTF-8: {}", path.display()))?;
    let external_dir = Dir::open_ambient_dir(&external_root, ambient_authority())
        .map_err(|error| format!("opening the external tree: {error}"))?;
    external_dir
        .create_dir_all("conf.d")
        .map_err(|error| format!("creating conf.d: {error}"))?;
    external_dir
        .write("conf.d/extra.conf", "ServerAliveInterval 73\n")
        .map_err(|error| format!("writing external include: {error}"))?;
    system.write(
        "ssh_config",
        "Include ${CONFIG_FILE}\nServerAliveInterval 15\n",
    )?;
    let external_path = external_root.join("conf.d/extra.conf");
    let generated = generated_for_env(
        &system,
        Some(&user_config_path(&user)),
        &[("CONFIG_FILE", external_path.as_str())],
    )?;
    let args = vec![
        std::ffi::OsString::from("-F"),
        std::ffi::OsString::from(generated.path().as_str()),
    ];

    let rendered =
        ssh_effective_config_with_env(&args, &[("CONFIG_FILE", external_path.as_str())])?;

    ensure(
        option_value(&rendered, "serveraliveinterval").as_deref() == Some("73"),
        format!("the absolute environment include must load: {rendered}"),
    )?;
    let generated_root = generated.path().parent().expect("generated tree root");
    let generated_dir = Dir::open_ambient_dir(generated_root, ambient_authority())
        .map_err(|error| format!("opening the generated tree: {error}"))?;
    let contents = generated_dir
        .read_to_string("config")
        .map_err(|error| format!("reading the generated config: {error}"))?;
    let prefixed = format!(
        "/etc/ssh/{}",
        external_path.as_str().trim_start_matches('/')
    );
    ensure(
        !contents.contains(&prefixed),
        format!("the absolute environment expansion must not be prefixed: {contents}"),
    )
}

/// A nested relative include inside a `%h`-selected system include keeps the
/// system base instead of resolving under the user's `~/.ssh`.
#[rstest]
fn nested_relative_include_reached_through_a_host_token_keeps_the_system_base() -> Result<(), String>
{
    let user = FakeHome::with_user_config("Host *\n  IdentitiesOnly yes\n")?;
    let system = FakeSystem::empty()?;
    system.write(
        "ssh_config",
        "Include ssh_config.d/%h.conf\nServerAliveInterval 15\n",
    )?;
    system.write(
        "ssh_config.d/mriya-precedence.invalid.conf",
        "Include nested/extra.conf\n",
    )?;
    system.write("nested/extra.conf", "ServerAliveInterval 64\n")?;
    let user_nested = user.path.join(".ssh/nested");
    let user_dir = Dir::open_ambient_dir(&user.path, ambient_authority())
        .map_err(|error| format!("opening fake home: {error}"))?;
    user_dir
        .create_dir_all(".ssh/nested")
        .map_err(|error| format!("creating user nested config: {error}"))?;
    user_dir
        .write(".ssh/nested/extra.conf", "ServerAliveInterval 99\n")
        .map_err(|error| format!("writing user nested config: {error}"))?;
    ensure(user_nested.exists(), "the decoy user nested config exists")?;
    let generated = generated_for(&system, Some(&user_config_path(&user)))?;
    let args = vec![
        std::ffi::OsString::from("-F"),
        std::ffi::OsString::from(generated.path().as_str()),
    ];

    let rendered = ssh_effective_config_from_args(&args)?;

    ensure(
        option_value(&rendered, "serveraliveinterval").as_deref() == Some("64"),
        format!(
            "the nested system include reached through %h must keep the system base: {rendered}"
        ),
    )
}

/// A file copied once by an inactive static include is still materialized when
/// a later active token-bearing include selects the same file.
#[rstest]
fn a_previously_copied_include_is_materialized_for_a_later_token_bearing_include()
-> Result<(), String> {
    let user = FakeHome::with_user_config("Host *\n  IdentitiesOnly yes\n")?;
    let system = FakeSystem::empty()?;
    system.write(
        "ssh_config",
        concat!(
            "Host other.invalid\n",
            "  Include ssh_config.d/target.conf\n",
            "Host *\n",
            "  Include ssh_config.d/%h.conf\n",
            "ServerAliveInterval 15\n",
        ),
    )?;
    system.write("ssh_config.d/target.conf", "ServerAliveInterval 69\n")?;
    let generated = generated_for(&system, Some(&user_config_path(&user)))?;
    let args = vec![
        std::ffi::OsString::from("-F"),
        std::ffi::OsString::from(generated.path().as_str()),
    ];

    let rendered = ssh_effective_config_for_host(&args, "target")?;

    ensure(
        option_value(&rendered, "serveraliveinterval").as_deref() == Some("69"),
        format!(
            "the active token-bearing include must load the previously copied file: {rendered}"
        ),
    )
}

/// An absolute token-bearing include outside the system base keeps system
/// include semantics for its nested relative includes.
#[rstest]
fn absolute_token_bearing_include_keeps_system_semantics_for_nested_includes() -> Result<(), String>
{
    let user = FakeHome::with_user_config("Host *\n  IdentitiesOnly yes\n")?;
    let user_dir = Dir::open_ambient_dir(&user.path, ambient_authority())
        .map_err(|error| format!("opening fake home: {error}"))?;
    user_dir
        .write(".ssh/nested.conf", "ServerAliveInterval 99\n")
        .map_err(|error| format!("writing decoy user nested config: {error}"))?;
    let system = FakeSystem::empty()?;
    system.write("nested.conf", "ServerAliveInterval 64\n")?;
    let external = tempfile::TempDir::new()
        .map_err(|error| format!("creating the external include tree: {error}"))?;
    let external_root = Utf8PathBuf::from_path_buf(external.path().to_path_buf())
        .map_err(|path| format!("external tree is not UTF-8: {}", path.display()))?;
    let external_dir = Dir::open_ambient_dir(&external_root, ambient_authority())
        .map_err(|error| format!("opening the external tree: {error}"))?;
    external_dir
        .write("target.conf", "Include nested.conf\n")
        .map_err(|error| format!("writing external include: {error}"))?;
    system.write(
        "ssh_config",
        &format!("Include {external_root}/%h.conf\nServerAliveInterval 15\n"),
    )?;
    let generated = generated_for(&system, Some(&user_config_path(&user)))?;
    let args = vec![
        std::ffi::OsString::from("-F"),
        std::ffi::OsString::from(generated.path().as_str()),
    ];

    let rendered = ssh_effective_config_for_host(&args, "target")?;

    ensure(
        option_value(&rendered, "serveraliveinterval").as_deref() == Some("64"),
        format!(
            "the nested include from the external token-bearing include must use system semantics: {rendered}"
        ),
    )
}

/// A POSIX character class in a system include selects the intended file and
/// not a decoy whose name contains the class text literally, and a nested
/// include inside the selected file keeps the system base.
#[rstest]
fn a_posix_character_class_selects_the_intended_system_include() -> Result<(), String> {
    let user = FakeHome::with_user_config("Host *\n  IdentitiesOnly yes\n")?;
    let user_dir = Dir::open_ambient_dir(&user.path, ambient_authority())
        .map_err(|error| format!("opening fake home: {error}"))?;
    user_dir
        .create_dir_all(".ssh/nested")
        .map_err(|error| format!("creating decoy user nested directory: {error}"))?;
    user_dir
        .write(".ssh/nested/inside.conf", "ServerAliveInterval 97\n")
        .map_err(|error| format!("writing decoy user nested config: {error}"))?;
    let system = FakeSystem::empty()?;
    system.write(
        "ssh_config",
        "Include ssh_config.d/[[:digit:]]-*.conf\nServerAliveInterval 15\n",
    )?;
    system.write("ssh_config.d/1-extra.conf", "Include nested/inside.conf\n")?;
    system.write("ssh_config.d/d]-extra.conf", "ServerAliveInterval 99\n")?;
    system.write("nested/inside.conf", "ServerAliveInterval 71\n")?;
    let generated = generated_for(&system, Some(&user_config_path(&user)))?;
    let args = vec![
        std::ffi::OsString::from("-F"),
        std::ffi::OsString::from(generated.path().as_str()),
    ];

    let rendered = ssh_effective_config_from_args(&args)?;

    ensure(
        option_value(&rendered, "serveraliveinterval").as_deref() == Some("71"),
        format!(
            "the digit class must select 1-extra.conf and keep its nested include on the system base: {rendered}"
        ),
    )
}

/// An escaped metacharacter in a system include names the literal file, not a
/// wildcard match, and keeps nested includes on the system base.
#[rstest]
fn an_escaped_metacharacter_selects_the_literal_system_include() -> Result<(), String> {
    let user = FakeHome::with_user_config("Host *\n  IdentitiesOnly yes\n")?;
    let user_dir = Dir::open_ambient_dir(&user.path, ambient_authority())
        .map_err(|error| format!("opening fake home: {error}"))?;
    user_dir
        .create_dir_all(".ssh/nested")
        .map_err(|error| format!("creating decoy user nested directory: {error}"))?;
    user_dir
        .write(".ssh/nested/literal.conf", "ServerAliveInterval 97\n")
        .map_err(|error| format!("writing decoy user nested config: {error}"))?;
    let system = FakeSystem::empty()?;
    system.write(
        "ssh_config",
        "Include ssh_config.d/foo\\?.conf\nServerAliveInterval 15\n",
    )?;
    system.write("ssh_config.d/foo?.conf", "Include nested/literal.conf\n")?;
    system.write("ssh_config.d/foo?x.conf", "ServerAliveInterval 99\n")?;
    system.write("nested/literal.conf", "ServerAliveInterval 68\n")?;
    let generated = generated_for(&system, Some(&user_config_path(&user)))?;
    let args = vec![
        std::ffi::OsString::from("-F"),
        std::ffi::OsString::from(generated.path().as_str()),
    ];

    let rendered = ssh_effective_config_from_args(&args)?;

    ensure(
        option_value(&rendered, "serveraliveinterval").as_deref() == Some("68"),
        format!(
            "the escaped question mark must select foo?.conf and keep its nested include on the system base: {rendered}"
        ),
    )
}
