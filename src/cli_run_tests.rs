//! Unit tests for the `mriya run` CLI pipeline.
//!
//! The stdout-isolation case runs the real pipeline in a child copy of this
//! test binary so it can observe the process standard streams the streaming
//! runner writes to. The child uses a loopback backend, a fake SSH transport
//! and a fake rsync, so no cloud provider is needed, while collection exercises
//! the same SSH calls that print the internal root-identity marker.

#![cfg(unix)]

use std::{
    net::{IpAddr, Ipv4Addr},
    process::Command,
};

use camino::Utf8PathBuf;
use cap_std::{
    ambient_authority,
    fs::{Permissions, PermissionsExt as _},
    fs_utf8::Dir,
};
use mriya::{
    Backend,
    BootVolumePlan,
    BootVolumeType,
    Cancellation,
    CleanupFailure,
    CleanupReport,
    CompatibilityDefault,
    DeviceRef,
    Disposition,
    InstanceHandle,
    InstanceNetworking,
    InstanceRequest,
    ResourceKind,
    ResourceLedger,
    ResourceRef,
    ScalewayBackendError,
    StreamingCommandRunner,
    SyncConfig,
    Syncer,
    VolumeBackend,
    VolumeHandle,
    VolumeRequest,
    backend::BackendFuture,
};
use tempfile::TempDir;

use super::{PreparedRun, execute_prepared_run};
use crate::cli::RunCommand;

/// The variable that makes this binary act as its own child.
const CHILD_VARIABLE: &str = "MRIYA_CLI_STDOUT_CHILD";

/// The variable naming the fake SSH transport for the child.
const SSH_VARIABLE: &str = "MRIYA_CLI_STDOUT_SSH";

/// The variable naming the fake rsync for the child.
const RSYNC_VARIABLE: &str = "MRIYA_CLI_STDOUT_RSYNC";

/// The variable naming the collection destination for the child.
const COLLECT_TO_VARIABLE: &str = "MRIYA_CLI_STDOUT_COLLECT_TO";

/// The names of the child and parent libtest entries.
const CHILD_TEST: &str = "cli_run::tests::stdout_isolation_child";

/// The output the fake SSH emits for the workload command.
const WORKLOAD_OUTPUT: &str = "workload-out";

/// The internal marker the boundary check prints and collection must capture.
const IDENTITY_MARKER: &str = "mriya-root-identity=";

/// The prefix of the collection summary line the CLI prints on stderr.
const SUMMARY_PREFIX: &str = "collection: results:";

/// A fake SSH transport that answers the run's remote calls.
///
/// The boundary check is answered with the identity marker so the test can
/// prove that collection captures it without forwarding it to stdout; the
/// workload is answered with its own stdout line.
const FAKE_SSH: &str = concat!(
    "#!/bin/sh\n",
    "last=\n",
    "for arg in \"$@\"; do last=$arg; done\n",
    "case \"$last\" in\n",
    "  *mriya-root-identity=*) printf 'mriya-root-identity=123:456\\n'; exit 0;;\n",
    "esac\n",
    "case \"$last\" in\n",
    "  *'echo workload-out'*) printf 'workload-out\\n'; exit 0;;\n",
    "esac\n",
    "exit 0\n"
);

/// A fake rsync that stages an empty digest listing for the digest fetch.
///
/// The digest fetch copies a remote `.sha256` file into the staging directory;
/// the fake creates that file with empty content so the empty local tree
/// verifies against an empty listing. Every other transfer succeeds silently.
const FAKE_RSYNC: &str = concat!(
    "#!/bin/sh\n",
    "dest=\n",
    "prev=\n",
    "for arg in \"$@\"; do prev=$dest; dest=$arg; done\n",
    "case \"$prev\" in\n",
    "  *:*.sha256)\n",
    "    operand=${prev#*:}\n",
    "    relative=${operand#/./}\n",
    "    mkdir -p \"$dest/$(dirname \"$relative\")\" || exit 1\n",
    "    : > \"$dest/$relative\"\n",
    "    ;;\n",
    "esac\n",
    "exit 0\n"
);

/// A loopback backend that provisions nothing and verifies its own cleanup.
struct LoopbackBackend;

impl Backend for LoopbackBackend {
    type Error = ScalewayBackendError;

    fn preflight<'a>(
        &'a self,
        _request: &'a InstanceRequest,
    ) -> BackendFuture<'a, BootVolumePlan, Self::Error> {
        Box::pin(async {
            Ok(BootVolumePlan::new(
                BootVolumeType::Local,
                20_000_000_000,
                CompatibilityDefault::default(),
            ))
        })
    }

    fn create<'a>(
        &'a self,
        request: &'a InstanceRequest,
        ledger: &'a ResourceLedger,
    ) -> BackendFuture<'a, InstanceHandle, Self::Error> {
        Box::pin(async move {
            ledger
                .record(
                    ResourceRef::server("loopback-id", &request.zone),
                    Disposition::Owned,
                )
                .map_err(|error| ScalewayBackendError::Config(error.to_string()))?;
            Ok(InstanceHandle {
                id: String::from("loopback-id"),
                zone: request.zone.clone(),
                boot_volume: None,
            })
        })
    }

    fn wait_for_ready<'a>(
        &'a self,
        _handle: &'a InstanceHandle,
    ) -> BackendFuture<'a, InstanceNetworking, Self::Error> {
        Box::pin(async {
            Ok(InstanceNetworking {
                public_ip: IpAddr::V4(Ipv4Addr::LOCALHOST),
                ssh_port: 22,
            })
        })
    }

    fn destroy(&self, _handle: InstanceHandle) -> BackendFuture<'_, (), Self::Error> {
        Box::pin(async { Ok(()) })
    }

    fn cleanup<'a>(
        &'a self,
        ledger: &'a ResourceLedger,
    ) -> BackendFuture<'a, CleanupReport, CleanupFailure> {
        Box::pin(async move {
            let entries = ledger.entries();
            let has_server = entries
                .iter()
                .any(|entry| entry.resource.kind() == ResourceKind::Server);
            if !has_server {
                let mut failure = CleanupFailure::new();
                failure.add_cause("cleanup found no server in the run's ledger");
                return Err(failure);
            }
            Ok(CleanupReport {
                removed: entries
                    .iter()
                    .filter(|entry| entry.is_deletable())
                    .map(|entry| entry.resource.clone())
                    .collect(),
                preserved: entries
                    .iter()
                    .filter(|entry| !entry.is_deletable())
                    .map(|entry| entry.resource.clone())
                    .collect(),
                warnings: Vec::new(),
            })
        })
    }
}

impl VolumeBackend for LoopbackBackend {
    fn device_ref(&self, volume_id: &str) -> DeviceRef {
        DeviceRef::new(format!("/dev/disk/by-id/scsi-0SCW_BSSD_{volume_id}"))
    }

    fn create_volume<'a>(
        &'a self,
        _request: &'a VolumeRequest,
        _ledger: &'a ResourceLedger,
    ) -> BackendFuture<'a, VolumeHandle, Self::Error> {
        Box::pin(async {
            Err(ScalewayBackendError::Config(String::from(
                "the loopback backend creates no volumes",
            )))
        })
    }
}

/// Returns the child's fake SSH path, failing when the fixture is absent.
fn child_variable(name: &str) -> Result<String, String> {
    std::env::var(name).map_err(|error| format!("reading {name}: {error}"))
}

/// Builds the run command that collects `results` and echoes the workload.
fn collection_command(collect_to: String) -> RunCommand {
    RunCommand {
        instance_type: None,
        image: None,
        cloud_init: None,
        cloud_init_file: None,
        collect: vec![String::from("results")],
        collect_to: Some(collect_to),
        collect_digest_timeout: None,
        timeout: None,
        command: vec![String::from("echo"), String::from(WORKLOAD_OUTPUT)],
    }
}

/// Writes one executable script below `dir`.
fn write_script(dir: &Dir, name: &str, contents: &str) -> Result<(), String> {
    dir.write(name, contents)
        .map_err(|error| format!("writing {name}: {error}"))?;
    dir.set_permissions(name, Permissions::from_mode(0o755))
        .map_err(|error| format!("making {name} executable: {error}"))
}

/// Creates a directory below `dir` and returns its absolute path.
fn create_directory(dir: &Dir, root: &Utf8PathBuf, name: &str) -> Result<Utf8PathBuf, String> {
    dir.create_dir_all(name)
        .map_err(|error| format!("creating {name}: {error}"))?;
    Ok(root.join(name))
}

/// Child half of the stdout-isolation case, run by its own test process.
#[test]
fn stdout_isolation_child() -> Result<(), String> {
    if std::env::var_os(CHILD_VARIABLE).is_none() {
        return Ok(());
    }
    let ssh_bin = child_variable(SSH_VARIABLE)?;
    let rsync_bin = child_variable(RSYNC_VARIABLE)?;
    let collect_to = child_variable(COLLECT_TO_VARIABLE)?;
    let config = SyncConfig {
        rsync_bin,
        ssh_bin,
        ssh_user: String::from("ubuntu"),
        remote_path: String::from("/remote/path"),
        ssh_batch_mode: true,
        ssh_strict_host_key_checking: false,
        ssh_known_hosts_file: String::from("/dev/null"),
        ssh_identity_file: None,
        volume_mount_path: String::from("/mriya"),
        route_build_caches: false,
        create_cache_directories: false,
    };
    let cancellation = Cancellation::never();
    let syncer = Syncer::new(config, StreamingCommandRunner::new(cancellation.scope()))
        .map_err(|error| format!("building the syncer: {error}"))?;
    let request = InstanceRequest::builder()
        .image_label("ubuntu")
        .instance_type("DEV1-S")
        .zone("fr-par-1")
        .project_id("project")
        .architecture("x86_64")
        .build()
        .map_err(|error| format!("building the instance request: {error}"))?;
    let runtime = tokio::runtime::Runtime::new()
        .map_err(|error| format!("starting the async runtime: {error}"))?;
    let status = runtime
        .block_on(execute_prepared_run(
            collection_command(collect_to),
            &cancellation,
            PreparedRun {
                backend: LoopbackBackend,
                request,
                syncer,
            },
        ))
        .map_err(|error| format!("the CLI run failed: {error}"))?;
    if status != 0 {
        return Err(format!("expected exit status 0, got {status}"));
    }
    Ok(())
}

/// Collection must capture the identity marker without forwarding it.
///
/// The child runs the full CLI pipeline with a fake SSH transport that prints
/// the internal boundary-check marker. The parent captures the child's streams
/// and asserts the workload output is present, the marker is absent from both
/// streams, and the collection summary reaches stderr.
#[test]
fn collection_output_is_isolated_from_workload_stdout() -> Result<(), String> {
    if std::env::var_os(CHILD_VARIABLE).is_some() {
        return Ok(());
    }
    let temp = TempDir::new().map_err(|error| format!("creating the fixture: {error}"))?;
    let root = Utf8PathBuf::from_path_buf(temp.path().to_path_buf())
        .map_err(|path| format!("the fixture path is not UTF-8: {}", path.display()))?;
    let dir = Dir::open_ambient_dir(&root, ambient_authority())
        .map_err(|error| format!("opening the fixture: {error}"))?;
    write_script(&dir, "ssh", FAKE_SSH)?;
    write_script(&dir, "rsync", FAKE_RSYNC)?;
    let workspace = create_directory(&dir, &root, "workspace")?;
    let state = create_directory(&dir, &root, "state")?;
    let home = create_directory(&dir, &root, "home")?;
    let collect_to = root.join("artefacts");

    let executable =
        std::env::current_exe().map_err(|error| format!("locating the test binary: {error}"))?;
    let output = Command::new(executable)
        .args(["--exact", CHILD_TEST, "--nocapture"])
        .current_dir(workspace.as_std_path())
        .env(CHILD_VARIABLE, "1")
        .env(SSH_VARIABLE, root.join("ssh").as_str())
        .env(RSYNC_VARIABLE, root.join("rsync").as_str())
        .env(COLLECT_TO_VARIABLE, collect_to.as_str())
        .env("MRIYA_STATE_DIR", state.as_str())
        .env("HOME", home.as_str())
        .output()
        .map_err(|error| format!("running the child test: {error}"))?;
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    if !output.status.success() {
        return Err(format!(
            "the child failed ({}); stdout:\n{stdout}\nstderr:\n{stderr}",
            output.status
        ));
    }
    if !stdout.contains("1 passed") {
        return Err(format!(
            "the child ran no test, so it proved nothing: {}",
            stdout.trim()
        ));
    }
    if !stdout.contains(WORKLOAD_OUTPUT) {
        return Err(format!(
            "the workload output must reach stdout; stdout:\n{stdout}"
        ));
    }
    if stdout.contains(IDENTITY_MARKER) {
        return Err(format!(
            "the collection identity marker must not reach stdout; stdout:\n{stdout}"
        ));
    }
    if stderr.contains(IDENTITY_MARKER) {
        return Err(format!(
            "the collection identity marker must not reach stderr; stderr:\n{stderr}"
        ));
    }
    if !stderr.contains(SUMMARY_PREFIX) {
        return Err(format!(
            "the collection summary must reach stderr; stderr:\n{stderr}"
        ));
    }
    Ok(())
}
