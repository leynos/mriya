//! End-to-end guard tests with the production rsync and SSH wrapper shape.
//!
//! These tests run the installed `rsync` against a local fake `ssh` transport
//! so the production `--rsync-path` guard and guarded workspace source are
//! exercised together. They prove a normal workspace transfers and a workspace
//! root replaced by a symlink is rejected before any outside file is read.

#![cfg(unix)]

use std::process::Command;

use camino::Utf8PathBuf;
use cap_std::{
    ambient_authority,
    fs::{Permissions, PermissionsExt as _},
    fs_utf8::Dir,
};
use mriya::{
    InstanceNetworking,
    sync::{ProcessCommandRunner, SyncConfig, Syncer},
};
use tempfile::TempDir;

/// Returns `Ok(())` when `condition` holds, otherwise an error carrying `message`.
fn ensure(condition: bool, message: impl Into<String>) -> Result<(), String> {
    if condition {
        Ok(())
    } else {
        Err(message.into())
    }
}

/// Fails with installation guidance when the real `rsync` binary is missing.
fn require_rsync() -> Result<(), String> {
    let output = Command::new("rsync")
        .arg("--version")
        .output()
        .map_err(|error| {
            format!(
                "the guard transport test needs an rsync binary on PATH; install rsync and retry: \
                 {error}"
            )
        })?;
    if output.status.success() {
        Ok(())
    } else {
        Err(format!(
            "rsync --version failed: {}",
            String::from_utf8_lossy(&output.stderr)
        ))
    }
}

/// A temporary guest tree, destination and fake SSH transport.
struct GuardFixture {
    _temp: TempDir,
    root: Utf8PathBuf,
    workspace: Utf8PathBuf,
    outside: Utf8PathBuf,
    destination: Utf8PathBuf,
    fake_ssh: Utf8PathBuf,
}

impl GuardFixture {
    /// Builds the fixture with a workspace and an outside directory holding a
    /// secret.
    fn new() -> Result<Self, String> {
        let temp = TempDir::new().map_err(|error| format!("creating fixture: {error}"))?;
        let root = Utf8PathBuf::from_path_buf(temp.path().to_path_buf())
            .map_err(|path| format!("fixture path is not UTF-8: {}", path.display()))?;
        let workspace = root.join("workspace");
        let outside = root.join("outside");
        let destination = root.join("artefacts");
        let dir = open(&root)?;
        dir.create_dir_all("workspace/results")
            .map_err(|error| format!("creating workspace: {error}"))?;
        dir.create_dir_all("outside/results")
            .map_err(|error| format!("creating outside: {error}"))?;
        dir.create_dir_all("artefacts")
            .map_err(|error| format!("creating destination: {error}"))?;
        dir.write("workspace/results/a.txt", b"inside")
            .map_err(|error| format!("writing workspace file: {error}"))?;
        dir.write("outside/results/secret.txt", b"secret")
            .map_err(|error| format!("writing outside file: {error}"))?;
        let fake_ssh = root.join("fake-ssh");
        dir.write(
            "fake-ssh",
            concat!(
                "#!/bin/sh\n",
                "while [ $# -gt 0 ]; do\n",
                "  case \"$1\" in\n",
                "    -l|-o|-p|-F|-i|-c) shift 2;;\n",
                "    --) shift; break;;\n",
                "    -*) shift;;\n",
                "    *) break;;\n",
                "  esac\n",
                "done\n",
                "host=$1; shift\n",
                "exec sh -c \"$*\"\n"
            ),
        )
        .map_err(|error| format!("writing fake ssh: {error}"))?;
        dir.set_permissions("fake-ssh", Permissions::from_mode(0o755))
            .map_err(|error| format!("making fake ssh executable: {error}"))?;
        Ok(Self {
            _temp: temp,
            root,
            workspace,
            outside,
            destination,
            fake_ssh,
        })
    }

    /// Builds a production syncer whose SSH transport runs locally.
    fn syncer(&self) -> Result<Syncer<ProcessCommandRunner>, String> {
        let config = SyncConfig {
            rsync_bin: String::from("rsync"),
            ssh_bin: self.fake_ssh.to_string(),
            ssh_user: String::from("ubuntu"),
            remote_path: self.workspace.to_string(),
            ssh_batch_mode: true,
            ssh_strict_host_key_checking: false,
            ssh_known_hosts_file: String::from("/dev/null"),
            ssh_identity_file: None,
            volume_mount_path: String::from("/mriya"),
            route_build_caches: false,
            create_cache_directories: false,
        };
        Syncer::new(config, ProcessCommandRunner).map_err(|error| error.to_string())
    }

    /// Replaces the workspace root with a symlink to the outside directory.
    fn replace_root_with_symlink(&self) -> Result<(), String> {
        let dir = open(&self.root)?;
        dir.remove_dir_all("workspace")
            .map_err(|error| format!("removing workspace: {error}"))?;
        dir.symlink_contents(self.outside.as_str(), "workspace")
            .map_err(|error| format!("linking workspace: {error}"))
    }
}

/// Returns the networking details of the loopback fixture server.
fn loopback_networking() -> InstanceNetworking {
    InstanceNetworking {
        public_ip: "127.0.0.1".parse().expect("loopback address"),
        ssh_port: 22,
    }
}

/// Opens `path` through a capability handle.
fn open(path: &Utf8PathBuf) -> Result<Dir, String> {
    Dir::open_ambient_dir(path, ambient_authority())
        .map_err(|error| format!("opening {path}: {error}"))
}

/// Reads a file below the fixture destination.
fn read_destination(fixture: &GuardFixture, relative: &str) -> Result<Vec<u8>, String> {
    open(&fixture.destination)?.read(relative).map_err(|error| {
        format!(
            "reading destination {relative}: {error} (destination under {})",
            fixture.destination
        )
    })
}

#[test]
fn the_guarded_transfer_collects_a_normal_workspace() -> Result<(), String> {
    require_rsync()?;
    let fixture = GuardFixture::new()?;
    let syncer = fixture.syncer()?;

    syncer
        .fetch(
            &loopback_networking(),
            "results/a.txt",
            &fixture.destination,
        )
        .map_err(|error| format!("guarded fetch failed: {error}"))?;

    ensure(
        read_destination(&fixture, "results/a.txt")? == b"inside",
        "the guarded transfer must copy the declared workspace file",
    )?;
    ensure(
        read_destination(&fixture, "results/secret.txt").is_err(),
        "the outside file must not be copied",
    )?;
    Ok(())
}

#[test]
fn the_guarded_transfer_rejects_a_symlinked_workspace_root() -> Result<(), String> {
    require_rsync()?;
    let fixture = GuardFixture::new()?;
    fixture.replace_root_with_symlink()?;
    let syncer = fixture.syncer()?;

    let error = syncer
        .fetch(
            &loopback_networking(),
            "results/secret.txt",
            &fixture.destination,
        )
        .expect_err("a symlinked workspace root must be rejected");

    ensure(
        error.to_string().contains("symbolic link component") || error.to_string().contains("42"),
        format!("the guard rejection must be reported: {error}"),
    )?;
    ensure(
        read_destination(&fixture, "results/secret.txt").is_err(),
        "the outside file must not be copied through a symlinked root",
    )?;
    Ok(())
}
