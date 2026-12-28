//! Configuration-level tests for SSH option precedence.
//!
//! These tests build a `Syncer` and run the real `ssh -G` against its
//! generated configuration file, so the precedence OpenSSH applies to Mriya's
//! keepalive defaults is proven by the client itself rather than by
//! substring checks on argument vectors. Each case supplies its own `HOME` on
//! the child process, so no test mutates the process environment.

use std::process::Command;

use camino::Utf8PathBuf;
use cap_std::{
    ambient_authority,
    fs_utf8::{Dir, PermissionsExt as _},
};
use rstest::rstest;
use tempfile::TempDir;

use super::{
    super::{SyncError, Syncer},
    fixtures::base_config,
};
use crate::{sync::SyncConfig, test_support::ScriptedRunner};

/// A temporary home directory holding a user SSH configuration.
struct FakeHome {
    /// Keeps the temporary tree alive.
    _temp: TempDir,
    /// Absolute home path.
    path: Utf8PathBuf,
}

impl FakeHome {
    /// Creates a fake home with `~/.ssh/config` containing `contents`.
    ///
    /// Returns `Err` with a message when the tree cannot be created.
    fn with_user_config(contents: &str) -> Result<Self, String> {
        let temp = TempDir::new().map_err(|error| format!("creating the fake home: {error}"))?;
        let path = Utf8PathBuf::from_path_buf(temp.path().to_path_buf())
            .map_err(|path| format!("the fake home is not UTF-8: {}", path.display()))?;
        let dir = Dir::open_ambient_dir(&path, ambient_authority())
            .map_err(|error| format!("opening the fake home: {error}"))?;
        dir.create_dir_all(".ssh")
            .map_err(|error| format!("creating .ssh: {error}"))?;
        dir.write(".ssh/config", contents)
            .map_err(|error| format!("writing the user config: {error}"))?;
        Ok(Self { _temp: temp, path })
    }
}

/// A `Syncer` whose configuration names the real `ssh` binary.
fn real_ssh_syncer(
    overrides: impl FnOnce(SyncConfig) -> SyncConfig,
) -> Result<Syncer<ScriptedRunner>, SyncError> {
    let config = overrides(SyncConfig {
        ssh_identity_file: None,
        ..base_config()
    });
    Syncer::new(config, ScriptedRunner::new())
}

/// Runs `ssh -G` with the syncer's generated configuration and returns the
/// rendered options.
fn ssh_effective_config(
    syncer: &Syncer<ScriptedRunner>,
    env: &impl mockable::Env,
    port: u16,
) -> Result<String, String> {
    let args = syncer
        .common_ssh_options(port, env)
        .map_err(|error| format!("building SSH options: {error}"))?;
    let output = Command::new("ssh")
        .args(args)
        .arg("-G")
        .arg("mriya-precedence.invalid")
        .env("HOME", env.string("HOME").unwrap_or_default())
        .output()
        .map_err(|error| {
            format!(
                "the SSH precedence test needs a real ssh binary on PATH; install OpenSSH \
                 client (for example with `sudo apt-get install openssh-client`) and retry: \
                 {error}"
            )
        })?;
    if !output.status.success() {
        return Err(format!(
            "ssh -G failed: {}",
            String::from_utf8_lossy(&output.stderr)
        ));
    }
    String::from_utf8(output.stdout).map_err(|error| format!("ssh -G output is not UTF-8: {error}"))
}

/// Extracts one effective option value from `ssh -G` output.
fn option_value(rendered: &str, name: &str) -> Option<String> {
    rendered.lines().find_map(|line| {
        let mut parts = line.split_whitespace();
        (parts.next() == Some(name)).then(|| parts.next().unwrap_or_default().to_owned())
    })
}

/// Returns `Ok(())` when `condition` holds, otherwise an error carrying
/// `message`.
///
/// The tests in this module return `Result` so setup failures propagate with
/// `?`; this helper reports failed expectations without panicking inside a
/// `Result`-returning function.
fn ensure(condition: bool, message: impl Into<String>) -> Result<(), String> {
    if condition {
        Ok(())
    } else {
        Err(message.into())
    }
}

/// A user's keepalive settings override Mriya's defaults.
#[rstest]
fn a_user_keepalive_setting_overrides_the_mriya_defaults() -> Result<(), String> {
    let home = FakeHome::with_user_config(
        "Host *\n  ServerAliveInterval 77\n  ServerAliveCountMax 9\n  BatchMode no\n",
    )?;
    let syncer = real_ssh_syncer(|config| config).map_err(|error| error.to_string())?;
    let env = crate::test_helpers::mock_env(&[("HOME", home.path.as_str())]);

    let rendered = ssh_effective_config(&syncer, &env, 22)?;

    ensure(
        option_value(&rendered, "serveraliveinterval").as_deref() == Some("77"),
        format!("the user's ServerAliveInterval must win: {rendered}"),
    )?;
    ensure(
        option_value(&rendered, "serveralivecountmax").as_deref() == Some("9"),
        format!("the user's ServerAliveCountMax must win: {rendered}"),
    )?;
    ensure(
        option_value(&rendered, "batchmode").as_deref() == Some("yes"),
        format!("Mriya's command-line BatchMode still overrides the file: {rendered}"),
    )?;
    Ok(())
}

/// Missing keepalive values fall back to Mriya's defaults.
#[rstest]
fn no_user_keepalive_settings_use_the_mriya_defaults() -> Result<(), String> {
    let home = FakeHome::with_user_config("Host *\n  IdentitiesOnly yes\n")?;
    let syncer = real_ssh_syncer(|config| config).map_err(|error| error.to_string())?;
    let env = crate::test_helpers::mock_env(&[("HOME", home.path.as_str())]);

    let rendered = ssh_effective_config(&syncer, &env, 22)?;

    ensure(
        option_value(&rendered, "serveraliveinterval").as_deref() == Some("15"),
        format!("the fallback interval must apply: {rendered}"),
    )?;
    ensure(
        option_value(&rendered, "serveralivecountmax").as_deref() == Some("4"),
        format!("the fallback count must apply: {rendered}"),
    )?;
    Ok(())
}

/// A partial user setting keeps the default for the unset value.
#[rstest]
fn a_partial_user_keepalive_setting_keeps_the_other_default() -> Result<(), String> {
    let home = FakeHome::with_user_config("Host *\n  ServerAliveInterval 33\n")?;
    let syncer = real_ssh_syncer(|config| config).map_err(|error| error.to_string())?;
    let env = crate::test_helpers::mock_env(&[("HOME", home.path.as_str())]);

    let rendered = ssh_effective_config(&syncer, &env, 22)?;

    ensure(
        option_value(&rendered, "serveraliveinterval").as_deref() == Some("33"),
        format!("the user's interval must win: {rendered}"),
    )?;
    ensure(
        option_value(&rendered, "serveralivecountmax").as_deref() == Some("4"),
        format!("the unset count must retain the fallback: {rendered}"),
    )?;
    Ok(())
}

/// The generated file is private and removed when the syncer drops.
#[rstest]
fn the_generated_config_is_private_and_removed_with_the_syncer() -> Result<(), String> {
    let syncer = real_ssh_syncer(|config| config).map_err(|error| error.to_string())?;
    let path = syncer.ssh_config_path().to_path_buf();
    let parent = path.parent().expect("the generated config has a parent");
    let dir = Dir::open_ambient_dir(parent, ambient_authority())
        .map_err(|error| format!("opening the config directory: {error}"))?;
    let file_name = path.file_name().expect("the generated config has a name");
    let metadata = dir
        .metadata(file_name)
        .map_err(|error| format!("reading the config metadata: {error}"))?;
    ensure(
        metadata.permissions().mode() & 0o777 == 0o600,
        "the generated config must not be group- or world-readable",
    )?;

    drop(syncer);

    ensure(
        !path.exists(),
        format!("dropping the syncer must remove its generated config: {path}"),
    )?;
    Ok(())
}

/// The generated file includes the user and system configuration before the
/// fallback.
#[rstest]
fn the_generated_config_includes_user_and_system_files_before_the_fallback() -> Result<(), String> {
    let syncer = real_ssh_syncer(|config| config).map_err(|error| error.to_string())?;
    let path = syncer.ssh_config_path();
    let parent = path.parent().expect("the generated config has a parent");
    let dir = Dir::open_ambient_dir(parent, ambient_authority())
        .map_err(|error| format!("opening the config directory: {error}"))?;
    let contents = dir
        .read_to_string(path.file_name().expect("the generated config has a name"))
        .map_err(|error| format!("reading the generated config: {error}"))?;

    let user = contents
        .find("Include ~/.ssh/config")
        .ok_or_else(|| format!("the generated config must include the user config: {contents}"))?;
    let system = contents
        .find("Include /etc/ssh/ssh_config")
        .ok_or_else(|| {
            format!("the generated config must include the system config: {contents}")
        })?;
    let fallback = contents
        .find("Host *")
        .ok_or_else(|| format!("the generated config must have a fallback block: {contents}"))?;
    ensure(
        user < fallback && system < fallback,
        format!("both includes must precede the fallback: {contents}"),
    )?;
    Ok(())
}
