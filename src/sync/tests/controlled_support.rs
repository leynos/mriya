//! Shared fixtures and arrangement helpers for controlled sync tests.
//!
//! The sandbox owns a temporary tree together with a capability handle on its
//! root, so scripts are written and markers observed through that handle
//! rather than ambient paths. Tests requiring per-test script contents build
//! their scripts with [`Sandbox::write_script`] instead of sharing one fixed
//! fixture body.

#[cfg(target_os = "linux")]
use std::{thread::JoinHandle, time::Duration};

use camino::{Utf8Path, Utf8PathBuf};
#[cfg(unix)]
use cap_std::fs::{Permissions, PermissionsExt as _};
use cap_std::{ambient_authority, fs_utf8::Dir};
use rstest::fixture;
use tempfile::TempDir;

#[cfg(target_os = "linux")]
use super::controlled_helpers::wait_for_file;
#[cfg(target_os = "linux")]
use crate::run_control::{RunControl, StopReason};
use crate::sync::SyncConfig;
#[cfg(unix)]
use crate::sync::{ProcessCommandRunner, Syncer};

/// A temporary sandbox tree and the capability handle rooted at it.
pub(super) struct Sandbox {
    /// Keeps the temporary tree alive for the test's lifetime.
    _temp: TempDir,
    /// UTF-8 root of the sandbox.
    root: Utf8PathBuf,
    /// Capability handle on `root` for fixture writes and observations.
    dir: Dir,
}

impl Sandbox {
    /// Creates a temporary sandbox and opens a capability handle on its root.
    ///
    /// # Returns
    ///
    /// A sandbox ready for script writes and capability observations.
    ///
    /// # Errors
    ///
    /// Returns a message when the temporary directory cannot be created, its
    /// path is not UTF-8, or its capability handle cannot be opened.
    pub(super) fn open() -> Result<Self, String> {
        let temp = TempDir::new().map_err(|error| format!("tempdir: {error}"))?;
        let root = Utf8PathBuf::from_path_buf(temp.path().to_path_buf())
            .map_err(|path| format!("non-UTF-8 tempdir: {}", path.display()))?;
        let dir = Dir::open_ambient_dir(&root, ambient_authority())
            .map_err(|error| format!("opening sandbox root: {error}"))?;
        Ok(Self {
            _temp: temp,
            root,
            dir,
        })
    }

    /// Returns the UTF-8 root of the sandbox.
    pub(super) fn root(&self) -> &Utf8Path { &self.root }

    /// Returns a path inside the sandbox.
    pub(super) fn path(&self, name: &str) -> Utf8PathBuf { self.root.join(name) }

    /// Writes an executable script into the sandbox and returns its path text.
    ///
    /// # Parameters
    ///
    /// - `name`: file name within the sandbox root.
    /// - `body`: script contents.
    ///
    /// # Returns
    ///
    /// The absolute script path as UTF-8 text.
    ///
    /// # Errors
    ///
    /// Returns a message when the script cannot be written or made executable.
    #[cfg(unix)]
    pub(super) fn write_script(&self, name: &str, body: &str) -> Result<String, String> {
        self.dir
            .write(name, body.as_bytes())
            .map_err(|error| format!("writing script {name}: {error}"))?;
        self.dir
            .set_permissions(name, Permissions::from_mode(0o755))
            .map_err(|error| format!("marking script {name} executable: {error}"))?;
        Ok(self.path(name).into_string())
    }
}

/// Creates a fresh sandbox for a test.
#[mriya_test_macros::allow_fixture_expansion_lints]
#[fixture]
pub(super) fn sandbox() -> Result<Sandbox, String> { Sandbox::open() }

/// Builds a sync configuration using the fixture scripts and sandbox root.
///
/// # Parameters
///
/// - `sandbox`: sandbox supplying the remote path.
/// - `rsync`: executable path used as the rsync fixture.
/// - `ssh`: executable path used as the SSH fixture.
///
/// # Returns
///
/// A validated-shaped sync configuration pointing at both fixture scripts.
pub(super) fn sync_config(sandbox: &Sandbox, rsync: &str, ssh: &str) -> SyncConfig {
    SyncConfig {
        rsync_bin: rsync.to_owned(),
        ssh_bin: ssh.to_owned(),
        ssh_user: String::from("ubuntu"),
        remote_path: sandbox.root().as_str().to_owned(),
        ssh_batch_mode: true,
        ssh_strict_host_key_checking: false,
        ssh_known_hosts_file: String::from("/dev/null"),
        ssh_identity_file: None,
        volume_mount_path: String::from("/mriya"),
        route_build_caches: false,
        create_cache_directories: false,
    }
}

/// Builds a fixture script whose leader starts a descendant holding the
/// inherited pipe, records the descendant PID, writes a ready marker, and
/// sleeps until killed.
///
/// # Parameters
///
/// - `pid_file`: path where the descendant writes its process identifier.
/// - `ready`: path where the descendant marks itself ready.
///
/// # Returns
///
/// The shell script text for the fixture transport.
#[cfg(target_os = "linux")]
pub(super) fn holding_script(pid_file: &Utf8Path, ready: &Utf8Path) -> String {
    // Both paths are shell-escaped so a directory name with quotes or spaces
    // cannot break the script or inject shell syntax.
    let pid = shell_escape::unix::escape(pid_file.as_str().into());
    let escaped_ready = shell_escape::unix::escape(ready.as_str().into());
    format!(
        concat!(
            "#!/bin/sh\n",
            "sh -c 'printf %s $$ > \"$0\"; printf ready > \"$1\"; sleep 60' {pid} {ready} &\n",
            "wait\n",
        ),
        pid = pid,
        ready = escaped_ready,
    )
}

/// Runs a controlled phase and requests `reason` once the fixture is ready.
///
/// # Parameters
///
/// - `ready`: marker path written by the fixture phase.
/// - `reason`: stop reason recorded when the marker appears.
///
/// # Returns
///
/// The shared control and the stopper thread handle reporting whether the
/// marker was observed.
#[cfg(target_os = "linux")]
pub(super) fn stop_when_ready(
    ready: &Utf8Path,
    reason: StopReason,
) -> (RunControl, JoinHandle<bool>) {
    let control = RunControl::new();
    let stopper_control = control.clone();
    let ready_path = ready.to_path_buf();
    let handle = std::thread::spawn(move || {
        let observed = wait_for_file(&ready_path, Duration::from_secs(5));
        let _recorded = stopper_control.request_stop(reason);
        observed
    });
    (control, handle)
}

/// Builds a syncer whose SSH fixture runs the wrapped workload locally.
///
/// # Parameters
///
/// - `sandbox`: sandbox receiving the two fixture scripts.
///
/// # Returns
///
/// A syncer whose SSH script executes its final argument with `sh -c`.
///
/// # Errors
///
/// Returns a message when a fixture script cannot be written or the sync
/// configuration fails validation.
#[cfg(unix)]
pub(super) fn local_workload_syncer(
    sandbox: &Sandbox,
) -> Result<Syncer<ProcessCommandRunner>, String> {
    let rsync = sandbox.write_script("rsync-fixture", "#!/bin/sh\nexit 0\n")?;
    let ssh = sandbox.write_script(
        "ssh-local",
        "#!/bin/sh\nfor last do :; done\nexec sh -c \"$last\"\n",
    )?;
    let config = sync_config(sandbox, &rsync, &ssh);
    Syncer::new(config, ProcessCommandRunner).map_err(|error| format!("syncer: {error}"))
}
