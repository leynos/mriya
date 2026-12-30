//! Helpers for the live loopback SSH digest test.

use std::{
    net::TcpListener,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    time::{Duration, Instant},
};

use camino::{Utf8Path, Utf8PathBuf};
use cap_std::{
    ambient_authority,
    fs::{Permissions, PermissionsExt as _},
    fs_utf8::Dir,
};
use mriya::{InstanceNetworking, sync::SyncConfig};
use tempfile::TempDir;

/// Generates an Ed25519 key pair at `path` with no passphrase.
pub(super) fn generate_key(path: &Path) -> Result<(), String> {
    let status = Command::new("ssh-keygen")
        .args(["-q", "-t", "ed25519", "-N", ""])
        .arg("-f")
        .arg(path)
        .status()
        .map_err(|error| {
            format!(
                "the live digest test needs ssh-keygen on PATH (install OpenSSH client): {error}"
            )
        })?;
    ensure(
        status.success(),
        format!("ssh-keygen failed for {}", path.display()),
    )
}

/// Finds a free loopback TCP port.
pub(super) fn free_port() -> Result<u16, String> {
    let listener = TcpListener::bind("127.0.0.1:0")
        .map_err(|error| format!("binding a loopback port: {error}"))?;
    listener
        .local_addr()
        .map(|address| address.port())
        .map_err(|error| format!("reading the loopback port: {error}"))
}

/// Returns `Ok(())` when `condition` holds, otherwise an error carrying `message`.
pub(super) fn ensure(condition: bool, message: impl Into<String>) -> Result<(), String> {
    if condition {
        Ok(())
    } else {
        Err(message.into())
    }
}

/// The loopback guest environment kept alive for one test.
pub(super) struct GuestServer {
    child: Child,
    /// Keeps the guest tree alive until the server is dropped.
    _temp: TempDir,
    pub(super) guest: Utf8PathBuf,
    port: u16,
    user: String,
}

impl GuestServer {
    /// Starts a loopback `sshd` whose guest tree contains the fake digest tool.
    pub(super) fn start() -> Result<Self, String> {
        let temp = TempDir::new().map_err(|error| format!("creating the guest tree: {error}"))?;
        let root = Utf8PathBuf::from_path_buf(temp.path().to_path_buf())
            .map_err(|path| format!("guest path is not UTF-8: {}", path.display()))?;
        let dir = Dir::open_ambient_dir(&root, ambient_authority())
            .map_err(|error| format!("opening the guest tree: {error}"))?;
        let port = free_port()?;
        let user = current_user()?;
        prepare_guest_tree(&dir, &root, port)?;
        let log = dir
            .create("sshd.log")
            .map_err(|error| format!("creating the sshd log: {error}"))?
            .into_std();
        let child = Command::new(sshd_binary()?)
            .args(["-D", "-e", "-f"])
            .arg(root.join("sshd_config").as_std_path())
            .stdout(Stdio::null())
            .stderr(Stdio::from(log))
            .spawn()
            .map_err(|error| format!("starting the loopback sshd: {error}"))?;
        let server = Self {
            child,
            _temp: temp,
            guest: root.clone(),
            port,
            user,
        };
        server.wait_until_ready(&root.join("client_key"))?;
        Ok(server)
    }

    /// Waits until the server answers an authenticated `echo` probe.
    fn wait_until_ready(&self, key: &Utf8Path) -> Result<(), String> {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let output = self.ssh(key, "echo ready")?;
            if output.status.success() {
                return Ok(());
            }
            if Instant::now() >= deadline {
                return Err(format!(
                    "the loopback sshd did not become ready: {}",
                    String::from_utf8_lossy(&output.stderr)
                ));
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    }

    /// Runs one command through the real SSH client.
    pub(super) fn ssh(
        &self,
        key: &Utf8Path,
        command: &str,
    ) -> Result<std::process::Output, String> {
        Command::new("ssh")
            .args([
                "-i",
                key.as_str(),
                "-o",
                "IdentitiesOnly=yes",
                "-o",
                "StrictHostKeyChecking=no",
                "-o",
                "UserKnownHostsFile=/dev/null",
                "-o",
                "BatchMode=yes",
                "-p",
            ])
            .arg(self.port.to_string())
            .arg(format!("{}@127.0.0.1", self.user))
            .arg(command)
            .output()
            .map_err(|error| format!("starting the SSH probe: {error}"))
    }

    /// Builds a collection configuration pointing at this loopback server.
    pub(super) fn sync_config(&self) -> SyncConfig {
        SyncConfig {
            rsync_bin: String::from("rsync"),
            ssh_bin: String::from("ssh"),
            ssh_user: self.user.clone(),
            remote_path: self.guest.join("workspace").to_string(),
            ssh_batch_mode: true,
            ssh_strict_host_key_checking: false,
            ssh_known_hosts_file: String::from("/dev/null"),
            ssh_identity_file: Some(self.guest.join("client_key").to_string()),
            volume_mount_path: String::from("/mriya"),
            route_build_caches: false,
            create_cache_directories: false,
        }
    }

    /// Returns the networking needed to reach the server.
    pub(super) fn networking(&self) -> Result<InstanceNetworking, String> {
        let public_ip = "127.0.0.1"
            .parse()
            .map_err(|error| format!("parsing the loopback address: {error}"))?;
        Ok(InstanceNetworking {
            public_ip,
            ssh_port: self.port,
        })
    }

    /// Stops the server and removes its files.
    pub(super) fn stop(mut self) {
        drop(self.child.kill());
        drop(self.child.wait());
    }
}

impl Drop for GuestServer {
    fn drop(&mut self) {
        drop(self.child.kill());
        drop(self.child.wait());
    }
}

/// Writes the keys, fake digest tool and workspace for a fresh guest tree.
fn prepare_guest_tree(dir: &Dir, root: &Utf8Path, port: u16) -> Result<(), String> {
    generate_key(root.join("host_key").as_std_path())?;
    generate_key(root.join("client_key").as_std_path())?;
    let public_key = dir
        .read_to_string("client_key.pub")
        .map_err(|error| format!("reading the client public key: {error}"))?;
    dir.write("authorized_keys", public_key)
        .map_err(|error| format!("installing authorized keys: {error}"))?;
    set_mode(dir, "authorized_keys", 0o600)?;
    set_mode(dir, "host_key", 0o600)?;
    set_mode(dir, "client_key", 0o600)?;
    dir.create_dir_all("bin")
        .map_err(|error| format!("creating the fake tool directory: {error}"))?;
    dir.write(
        "bin/sha256sum",
        "#!/bin/sh\n# Hangs forever while sshd keeps answering keepalives.\nexec sleep 60\n",
    )
    .map_err(|error| format!("writing the fake sha256sum: {error}"))?;
    set_mode(dir, "bin/sha256sum", 0o755)?;
    dir.create_dir_all("workspace/results")
        .map_err(|error| format!("creating the workspace: {error}"))?;
    dir.write("workspace/results/a.txt", b"live digest")
        .map_err(|error| format!("writing the workspace file: {error}"))?;
    let sshd_config = format!(
        concat!(
            "Port {port}\n",
            "ListenAddress 127.0.0.1\n",
            "HostKey {root}/host_key\n",
            "PidFile {root}/sshd.pid\n",
            "AuthorizedKeysFile {root}/authorized_keys\n",
            "PubkeyAuthentication yes\n",
            "PasswordAuthentication no\n",
            "KbdInteractiveAuthentication no\n",
            "UsePAM no\n",
            "StrictModes no\n",
            "UseDNS no\n",
            "LogLevel ERROR\n",
            "SetEnv PATH={root}/bin:/usr/bin:/bin\n"
        ),
        port = port,
        root = root,
    );
    dir.write("sshd_config", sshd_config)
        .map_err(|error| format!("writing sshd config: {error}"))
}

/// Sets owner-only permissions on one file below the guest tree.
fn set_mode(dir: &Dir, relative: &str, mode: u32) -> Result<(), String> {
    dir.set_permissions(relative, Permissions::from_mode(mode))
        .map_err(|error| format!("setting mode {mode:o} on {relative}: {error}"))
}

/// Returns the current account name.
fn current_user() -> Result<String, String> {
    let output = Command::new("id")
        .arg("-un")
        .output()
        .map_err(|error| format!("reading the current user: {error}"))?;
    ensure(
        output.status.success(),
        "id -un must succeed to configure the loopback sshd",
    )?;
    String::from_utf8(output.stdout)
        .map(|user| user.trim().to_owned())
        .map_err(|error| format!("user name is not UTF-8: {error}"))
}

/// Locates the sshd binary, using an explicit override or the usual system paths.
fn sshd_binary() -> Result<PathBuf, String> {
    if let Ok(configured) = std::env::var("MRIYA_SSHD_BIN")
        && !configured.trim().is_empty()
    {
        return Ok(PathBuf::from(configured));
    }
    for candidate in ["/usr/sbin/sshd", "/usr/local/sbin/sshd"] {
        if Path::new(candidate).is_file() {
            return Ok(PathBuf::from(candidate));
        }
    }
    Err(String::from(
        "the live digest test needs sshd (install openssh-server or set MRIYA_SSHD_BIN)",
    ))
}

/// Returns whether the real `rsync` binary is available.
pub(super) fn rsync_available() -> bool {
    Command::new("rsync")
        .arg("--version")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|status| status.success())
}
