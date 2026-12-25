//! Real-rsync regression test for aliased comparison arm destinations.
//!
//! The comparison runs with the real `rsync` and `realpath` binaries through a
//! local SSH shim. A guest image can contain `<remote_path>/candidate` as a
//! symlink to `<remote_path>/baseline`; without the guest-side arm comparison
//! both exact transfers would target the same directory and the second would
//! overwrite the first arm's files. The comparison must reject the aliased arms
//! before either transfer, tear the instance down, and run neither workload.

use camino::Utf8PathBuf;
use cap_std::{
    ambient_authority,
    fs::{Permissions, PermissionsExt as _},
    fs_utf8::Dir,
};
use mriya::{
    ManifestMode,
    PairedRequest,
    RequestRecord,
    RunError,
    RunManifest,
    RunOrchestrator,
    RunRecorder,
    sync::{ProcessCommandRunner, SyncConfig, Syncer},
};
use tempfile::TempDir;

use super::{
    arm_sources::arm_sources,
    backend_double::CountingBackend,
    test_helpers::{request, staged_arms},
};

/// SSH shim that runs the remote command locally, so real `rsync` and real
/// `realpath` observe a local guest directory with a real symlink.
const SSH_SHIM: &str = r#"#!/bin/sh
while [ $# -gt 0 ]; do
  case "$1" in
    -p|-o|-i|-l|-b|-c|-E|-e|-F|-I|-J|-L|-m|-O|-Q|-R|-S|-W|-w) shift 2 ;;
    -*) shift ;;
    *) break ;;
  esac
done
[ $# -gt 0 ] || exit 255
shift
if [ $# -eq 1 ]; then
  exec /bin/sh -c "$1"
fi
exec "$@"
"#;

/// A temporary guest root with an SSH shim and a real symlinked arm.
struct Guest {
    /// Capability over the temporary guest root.
    dir: Dir,
    /// Keeps the temporary root alive.
    _temp: TempDir,
    /// Absolute guest root.
    root: Utf8PathBuf,
    /// Absolute SSH shim path.
    shim: Utf8PathBuf,
}

impl Guest {
    /// Creates the guest root, shim and `candidate -> baseline` symlink.
    fn new() -> Result<Self, String> {
        let temp = TempDir::new().map_err(|error| format!("creating the guest root: {error}"))?;
        let root = Utf8PathBuf::from_path_buf(temp.path().to_path_buf())
            .map_err(|path| format!("the guest root is not UTF-8: {}", path.display()))?;
        let dir = Dir::open_ambient_dir(&root, ambient_authority())
            .map_err(|error| format!("opening the guest root: {error}"))?;
        dir.create_dir_all("remote/path/baseline")
            .map_err(|error| format!("creating the baseline arm: {error}"))?;
        dir.symlink_contents("baseline", "remote/path/candidate")
            .map_err(|error| format!("creating the candidate symlink: {error}"))?;
        dir.write("ssh-shim", SSH_SHIM)
            .map_err(|error| format!("writing the SSH shim: {error}"))?;
        dir.set_permissions("ssh-shim", Permissions::from_mode(0o755))
            .map_err(|error| format!("making the SSH shim executable: {error}"))?;
        let shim = root.join("ssh-shim");
        Ok(Self {
            dir,
            _temp: temp,
            root,
            shim,
        })
    }

    /// Returns the syncer configuration pointing at this guest.
    fn sync_config(&self) -> SyncConfig {
        SyncConfig {
            rsync_bin: String::from("rsync"),
            ssh_bin: self.shim.to_string(),
            ssh_user: String::from("ubuntu"),
            remote_path: self.root.join("remote/path").to_string(),
            ssh_batch_mode: true,
            ssh_strict_host_key_checking: false,
            ssh_known_hosts_file: String::from("/dev/null"),
            ssh_identity_file: None,
            volume_mount_path: self.root.join("mriya").to_string(),
            route_build_caches: false,
            create_cache_directories: false,
        }
    }

    /// Reports whether the baseline arm directory received any entry.
    fn baseline_has_entries(&self) -> Result<bool, String> {
        let mut entries = self
            .dir
            .read_dir("remote/path/baseline")
            .map_err(|error| format!("reading the baseline arm: {error}"))?;
        Ok(entries.next().is_some())
    }
}

/// Builds an empty comparison manifest for the recorder.
fn compare_manifest(request: &mriya::InstanceRequest) -> RunManifest {
    RunManifest::new_at(
        "compare-1",
        ManifestMode::Compare,
        RequestRecord::from_request(request, |kind| kind.label().to_owned()),
        String::from("2026-01-01T00:00:00Z"),
    )
}

#[test]
fn a_guest_symlink_aliasing_an_arm_is_refused_before_any_real_transfer() {
    let guest = Guest::new().expect("the guest fixture should build");
    let sources = arm_sources().expect("the arm sources should build");
    let config = guest.sync_config();
    let arms = staged_arms(&sources, &config).expect("the arms should stage");
    let backend = CountingBackend::new();
    let syncer = Syncer::new(config, ProcessCommandRunner).expect("the syncer config is valid");
    let orchestrator = RunOrchestrator::new(backend.clone(), syncer);
    let request = request().expect("the request should build");
    let marker = guest.root.join("workload-ran");
    let remote_command = format!("touch {}", marker.as_str());
    let mut manifest = compare_manifest(&request);
    let mut recorder = RunRecorder::new(
        &mut manifest,
        vec![String::from("touch"), marker.to_string()],
    );

    let runtime = tokio::runtime::Runtime::new().expect("the runtime should start");
    let result = runtime.block_on(orchestrator.execute_paired(
        &PairedRequest {
            request: &request,
            arms: &arms,
            remote_command: &remote_command,
            pairs: 5,
        },
        &mut recorder,
    ));

    match result {
        Err(RunError::InvalidDestination { message }) => assert!(
            message.contains("overlaps arm"),
            "the aliased arms must be named: {message}"
        ),
        other => panic!("the aliased arms must be refused, got {other:?}"),
    }
    assert!(
        !marker.exists(),
        "neither workload may run after the refusal"
    );
    assert!(
        !guest
            .baseline_has_entries()
            .expect("the baseline arm should be readable"),
        "no exact transfer may populate the baseline arm"
    );
    assert_eq!(backend.create_calls(), 1);
    assert_eq!(
        backend.destroy_calls(),
        1,
        "the instance must be torn down after the refusal"
    );
    assert_eq!(manifest.outcome.status, mriya::RunStatus::Failed);
}
