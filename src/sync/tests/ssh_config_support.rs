//! Fixtures and `ssh -G` helpers for the SSH configuration tests.
//!
//! The helpers create temporary user, system and generated configuration trees
//! and run the real OpenSSH client to inspect effective options and include
//! traces.

#![cfg(unix)]

use std::process::Command;

use camino::{Utf8Path, Utf8PathBuf};
use cap_std::{ambient_authority, fs_utf8::Dir};
use tempfile::TempDir;

use super::super::ssh_config::SshConfigFile;

/// A temporary home directory holding a user SSH configuration.
pub(super) struct FakeHome {
    _temp: TempDir,
    pub(super) path: Utf8PathBuf,
}

impl FakeHome {
    /// Creates a fake home with `~/.ssh/config` containing `contents`.
    ///
    /// Returns `Err` with a message when the tree cannot be created.
    pub(super) fn with_user_config(contents: &str) -> Result<Self, String> {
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

/// Runs `ssh -G` with `args` and returns the rendered options.
pub(super) fn ssh_effective_config_from_args(
    args: &[std::ffi::OsString],
) -> Result<String, String> {
    ssh_effective_config_for_host(args, "mriya-precedence.invalid")
}

/// Runs `ssh -G` for `host` with `args` and returns the rendered options.
pub(super) fn ssh_effective_config_for_host(
    args: &[std::ffi::OsString],
    host: &str,
) -> Result<String, String> {
    let output = Command::new("ssh")
        .args(args)
        .arg("-G")
        .arg(host)
        .output()
        .map_err(|error| {
            format!(
                "the SSH precedence test needs a real ssh binary on PATH; install OpenSSH \
                 client (for example with `sudo apt-get install openssh-client`) and retry: \
                 {error}"
            )
        })?;
    ensure_ssh_success(&output, "ssh -G")
}

/// Runs `ssh -G` with `args`, adding `environment` through the child process
/// environment, and returns the rendered options.
pub(super) fn ssh_effective_config_with_env(
    args: &[std::ffi::OsString],
    environment: &[(&str, &str)],
) -> Result<String, String> {
    let mut command = Command::new("ssh");
    for (key, value) in environment {
        command.env(key, value);
    }
    let output = command
        .args(args)
        .arg("-G")
        .arg("mriya-precedence.invalid")
        .output()
        .map_err(|error| {
            format!(
                "the SSH include test needs a real ssh binary on PATH; install OpenSSH \
                 client and retry: {error}"
            )
        })?;
    ensure_ssh_success(&output, "ssh -G")
}

/// Runs `ssh -vvv -G` with `HOME` set to `HOME` and returns standard output
/// and the diagnostic trace.
pub(super) fn ssh_debug_config_with_home(
    args: &[std::ffi::OsString],
    env_home: &Utf8Path,
) -> Result<(String, String), String> {
    let output = Command::new("ssh")
        .env("HOME", env_home.as_str())
        .args(args)
        .arg("-vvv")
        .arg("-G")
        .arg("mriya-precedence.invalid")
        .output()
        .map_err(|error| {
            format!(
                "the account-home isolation test needs a real ssh binary on PATH; install \
                 OpenSSH client (for example with `sudo apt-get install openssh-client`) and \
                 retry: {error}"
            )
        })?;
    if !output.status.success() {
        return Err(format!(
            "ssh -vvv -G failed: {}",
            String::from_utf8_lossy(&output.stderr)
        ));
    }
    let stdout = String::from_utf8(output.stdout)
        .map_err(|error| format!("ssh -G output is not UTF-8: {error}"))?;
    let stderr = String::from_utf8(output.stderr)
        .map_err(|error| format!("ssh diagnostic output is not UTF-8: {error}"))?;
    Ok((stdout, stderr))
}

/// Returns the account home directory from the password database.
pub(super) fn account_home_directory() -> Result<Utf8PathBuf, String> {
    let uid = Command::new("id")
        .arg("-u")
        .output()
        .map_err(|error| format!("reading the current uid: {error}"))?;
    if !uid.status.success() {
        return Err(format!(
            "id -u failed: {}",
            String::from_utf8_lossy(&uid.stderr)
        ));
    }
    let raw_uid = String::from_utf8(uid.stdout)
        .map_err(|error| format!("id output is not UTF-8: {error}"))?;
    let uid_text = raw_uid.trim();
    let entry = Command::new("getent")
        .args(["passwd", uid_text])
        .output()
        .map_err(|error| format!("looking up the account home: {error}"))?;
    if !entry.status.success() {
        return Err(format!(
            "getent passwd {uid_text} failed: {}",
            String::from_utf8_lossy(&entry.stderr)
        ));
    }
    let entry_text = String::from_utf8(entry.stdout)
        .map_err(|error| format!("passwd entry is not UTF-8: {error}"))?;
    let home = entry_text
        .trim_end()
        .split(':')
        .nth(5)
        .filter(|field| !field.is_empty())
        .ok_or_else(|| format!("passwd entry has no home directory: {entry_text:?}"))?;
    Ok(Utf8PathBuf::from(home))
}

/// Checks a `ssh -G` process result and returns its standard output.
pub(super) fn ensure_ssh_success(
    output: &std::process::Output,
    label: &str,
) -> Result<String, String> {
    if !output.status.success() {
        return Err(format!(
            "{label} failed: {}",
            String::from_utf8_lossy(&output.stderr)
        ));
    }
    String::from_utf8(output.stdout.clone())
        .map_err(|error| format!("ssh -G output is not UTF-8: {error}"))
}

/// Runs `ssh -vvv -G` with `HOME` set to `env_home` and returns the rendered
/// output and trace in one string.
pub(super) fn ssh_effective_config_with_debug(
    args: &[std::ffi::OsString],
    env_home: &Utf8Path,
) -> Result<String, String> {
    let (stdout, stderr) = ssh_debug_config_with_home(args, env_home)?;
    Ok(format!("{stdout}\n{stderr}"))
}

/// Extracts one effective option value from `ssh -G` output.
pub(super) fn option_value(rendered: &str, name: &str) -> Option<String> {
    rendered.lines().find_map(|line| {
        let mut parts = line.split_whitespace();
        (parts.next() == Some(name)).then(|| parts.next().unwrap_or_default().to_owned())
    })
}

/// Returns `Ok(())` when `condition` holds, otherwise an error carrying `message`.
pub(super) fn ensure(condition: bool, message: impl Into<String>) -> Result<(), String> {
    if condition {
        Ok(())
    } else {
        Err(message.into())
    }
}

/// Creates an explicit user config path inside a fake home.
pub(super) fn user_config_path(home: &FakeHome) -> Utf8PathBuf { home.path.join(".ssh/config") }

/// A temporary system configuration tree rooted at `ssh_config`.
pub(super) struct FakeSystem {
    _temp: TempDir,
    pub(super) root: Utf8PathBuf,
}

impl FakeSystem {
    /// Creates an empty system tree whose `ssh_config` exists and is empty.
    pub(super) fn empty() -> Result<Self, String> {
        let temp = TempDir::new().map_err(|error| format!("creating the system tree: {error}"))?;
        let root = Utf8PathBuf::from_path_buf(temp.path().to_path_buf())
            .map_err(|path| format!("the system tree is not UTF-8: {}", path.display()))?;
        let system = Self { _temp: temp, root };
        system.write("ssh_config", "")?;
        Ok(system)
    }

    /// Writes `contents` to `relative` below the system root, creating parents.
    pub(super) fn write(&self, relative: &str, contents: &str) -> Result<(), String> {
        let dir = self.capability()?;
        if let Some(parent) = Utf8Path::new(relative).parent()
            && !parent.as_str().is_empty()
        {
            dir.create_dir_all(parent)
                .map_err(|error| format!("creating {parent}: {error}"))?;
        }
        dir.write(relative, contents)
            .map_err(|error| format!("writing {relative}: {error}"))
    }

    /// Opens the system root through a capability handle.
    fn capability(&self) -> Result<Dir, String> {
        Dir::open_ambient_dir(&self.root, ambient_authority())
            .map_err(|error| format!("opening the system tree: {error}"))
    }
}

/// Creates a generated configuration over a temporary system tree and user
/// config, returning the tree and its generated file.
pub(super) fn generated_for(
    system: &FakeSystem,
    user: Option<&Utf8Path>,
) -> Result<SshConfigFile, String> {
    generated_for_env(system, user, &[])
}

/// Creates a generated configuration using `environment` for `${NAME}`
/// expansion in system includes.
pub(super) fn generated_for_env(
    system: &FakeSystem,
    user: Option<&Utf8Path>,
    environment: &[(&str, &str)],
) -> Result<SshConfigFile, String> {
    let env = crate::test_helpers::mock_env(environment);
    SshConfigFile::create_with_paths_and_env(
        &system.root.join("ssh_config"),
        &system.root,
        user,
        &env,
    )
    .map_err(|error| format!("creating the generated config: {error}"))
}
