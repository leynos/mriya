//! Builds and exposes the ordinary `mriya-janitor` binary for CLI tests.
//!
//! The build uses the same isolation as the `mriya` binary: no features are
//! enabled and the calling build's Cargo variables are removed, so the binary
//! under test is the one a release packs and the nested build reuses the
//! warmed dependency graph.

use std::{process::Command, sync::LazyLock};

use serde::Deserialize;

/// Describes failures while building the janitor test binary.
#[derive(Debug, thiserror::Error)]
pub(crate) enum BuildError {
    /// Cargo could not be started.
    #[error("failed to start Cargo build: {0}")]
    Spawn(#[source] std::io::Error),
    /// Cargo failed, with both output streams retained for diagnosis.
    #[error("Cargo build failed with status {status}\nstdout:\n{stdout}\nstderr:\n{stderr}")]
    CargoFailed {
        /// The status returned by Cargo.
        status: std::process::ExitStatus,
        /// Cargo's stdout, decoded as text.
        stdout: String,
        /// Cargo's stderr, decoded as text.
        stderr: String,
    },
    /// Cargo emitted a line that was not a valid JSON build message.
    #[error("invalid Cargo build message: {0}")]
    InvalidJson(#[from] serde_json::Error),
    /// Cargo emitted successful build output that was not valid UTF-8.
    #[error("Cargo build output was not valid UTF-8: {0}")]
    InvalidUtf8(#[source] std::str::Utf8Error),
    /// Cargo succeeded without reporting the requested binary executable.
    #[error("Cargo build did not report an executable for the mriya-janitor binary")]
    MissingExecutable,
}

/// The built janitor executable.
#[derive(Debug)]
pub(crate) struct TestBinary {
    /// Path reported by Cargo.
    executable: String,
}

impl TestBinary {
    /// Wraps the executable path Cargo reported for the janitor binary.
    fn new(executable: String) -> Self { Self { executable } }

    /// Creates a fresh command for one CLI assertion sequence.
    pub(crate) fn command(&self) -> assert_cmd::Command {
        assert_cmd::Command::new(&self.executable)
    }
}

#[derive(Deserialize)]
struct CargoMessage {
    reason: String,
    target: Option<CargoTarget>,
    executable: Option<String>,
}

#[derive(Deserialize)]
struct CargoTarget {
    name: String,
    kind: Vec<String>,
}

/// Extracts the executable path from Cargo's JSON output.
fn binary_from_output(output: &std::process::Output) -> Result<TestBinary, BuildError> {
    if !output.status.success() {
        return Err(BuildError::CargoFailed {
            status: output.status,
            stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
        });
    }
    let stdout = std::str::from_utf8(&output.stdout).map_err(BuildError::InvalidUtf8)?;
    let mut executable = None;
    for line in stdout.lines().filter(|line| !line.is_empty()) {
        let message: CargoMessage = serde_json::from_str(line)?;
        if message.reason == "compiler-artifact"
            && message.target.as_ref().is_some_and(|target| {
                target.name == "mriya-janitor" && target.kind.iter().any(|kind| kind == "bin")
            })
        {
            executable = message.executable.or(executable);
        }
    }
    executable
        .map(TestBinary::new)
        .ok_or(BuildError::MissingExecutable)
}

/// Cargo variables supplied by the test process's own compilation.
const CALLING_BUILD_VARIABLES: &[&str] = &[
    "CARGO_BIN_EXE_mriya",
    "CARGO_BIN_EXE_mriya-bench",
    "CARGO_BIN_EXE_mriya-janitor",
    "CARGO_CRATE_NAME",
    "CARGO_MANIFEST_DIR",
    "CARGO_MANIFEST_PATH",
    "CARGO_MAKEFLAGS",
    "CARGO_PKG_AUTHORS",
    "CARGO_PKG_DESCRIPTION",
    "CARGO_PKG_HOMEPAGE",
    "CARGO_PKG_LICENSE",
    "CARGO_PKG_LICENSE_FILE",
    "CARGO_PKG_NAME",
    "CARGO_PKG_README",
    "CARGO_PKG_REPOSITORY",
    "CARGO_PKG_RUST_VERSION",
    "CARGO_PKG_VERSION",
    "CARGO_PKG_VERSION_MAJOR",
    "CARGO_PKG_VERSION_MINOR",
    "CARGO_PKG_VERSION_PATCH",
    "CARGO_PKG_VERSION_PRE",
    "OUT_DIR",
];

/// Applies the isolated nested Cargo build configuration with `args`.
fn configure_build_command_with<'command>(
    command: &'command mut std::process::Command,
    args: &[&str],
) -> &'command mut std::process::Command {
    command
        .current_dir(env!("CARGO_MANIFEST_DIR"))
        .env("CARGO_NET_OFFLINE", "true")
        .args(args);
    for variable in CALLING_BUILD_VARIABLES {
        command.env_remove(variable);
    }
    command
}

/// The arguments of the janitor CLI-test build request.
const JANITOR_BUILD_ARGS: [&str; 4] = [
    "build",
    "--bin",
    "mriya-janitor",
    "--message-format=json-render-diagnostics",
];

/// The lazily built janitor binary.
static MRIYA_JANITOR_BIN: LazyLock<Result<TestBinary, BuildError>> =
    LazyLock::new(build_janitor_binary);

/// Builds the ordinary `mriya-janitor` binary using the Cargo executable.
fn build_janitor_binary() -> Result<TestBinary, BuildError> {
    let mut command = Command::new(env!("CARGO"));
    configure_build_command_with(&mut command, &JANITOR_BUILD_ARGS);
    let output = command.output().map_err(BuildError::Spawn)?;
    binary_from_output(&output)
}

/// Creates a fresh command for the lazily built `mriya-janitor` binary.
///
/// # Errors
///
/// Returns the error recorded when the binary build failed.
pub(crate) fn janitor_cmd() -> Result<assert_cmd::Command, &'static BuildError> {
    MRIYA_JANITOR_BIN.as_ref().map(TestBinary::command)
}

/// The janitor build helper uses the same isolation as the mriya build and
/// targets the `mriya-janitor` binary.
#[test]
fn janitor_build_is_isolated_and_targets_the_janitor_binary() {
    let mut command = Command::new(env!("CARGO"));
    let _configured = configure_build_command_with(&mut command, &JANITOR_BUILD_ARGS);

    assert_eq!(
        command.get_args().collect::<Vec<_>>(),
        JANITOR_BUILD_ARGS.map(std::ffi::OsStr::new).to_vec(),
        "the janitor build must select the janitor binary"
    );
    assert!(
        command
            .get_envs()
            .any(|(key, value)| key == "CARGO_NET_OFFLINE"
                && value == Some(std::ffi::OsStr::new("true"))),
        "the janitor build must run offline"
    );
    for variable in CALLING_BUILD_VARIABLES {
        assert!(
            command
                .get_envs()
                .any(|(key, value)| key == *variable && value.is_none()),
            "{variable} must be removed from the janitor build"
        );
    }
}

/// One isolated `mriya-janitor` production sweep against a closed loopback
/// proxy port, so provider requests fail fast without reaching Scaleway.
pub struct OfflineSweep {
    /// Prepared command for the sweep.
    command: std::process::Command,
    /// Temporary directories kept alive by the run.
    dirs: IsolatedDirs,
}

/// Temporary directories that keep one janitor run independent of the host.
pub struct IsolatedDirs {
    /// Isolated home directory; held only as an RAII guard.
    _home: tempfile::TempDir,
    /// Isolated working directory; held only as an RAII guard.
    _working_directory: tempfile::TempDir,
}

impl OfflineSweep {
    /// Builds a production sweep command with `interval_seconds` and a closed
    /// local proxy port.
    ///
    /// # Errors
    ///
    /// Returns the error message when the binary cannot be built.
    pub fn start(interval_seconds: &str) -> Result<Self, String> {
        let binary = janitor_cmd().map_err(|error| format!("build failed: {error}"))?;
        let home = tempfile::TempDir::new().map_err(|error| error.to_string())?;
        let working = tempfile::TempDir::new().map_err(|error| error.to_string())?;
        let closed = closed_loopback_port().map_err(|error| error.to_string())?;
        let mut command = std::process::Command::new(binary.get_program());
        command
            .env_clear()
            .env("SCW_SECRET_KEY", "dummy")
            .env("HTTPS_PROXY", format!("http://127.0.0.1:{closed}"))
            .env("https_proxy", format!("http://127.0.0.1:{closed}"))
            .env("HOME", home.path())
            .current_dir(working.path())
            .args([
                "--production",
                "--project-id",
                "11111111-2222-3333-4444-555555555555",
                "--zone",
                "fr-par-1",
                "--interval-seconds",
                interval_seconds,
            ]);
        Ok(Self {
            command,
            dirs: IsolatedDirs {
                _home: home,
                _working_directory: working,
            },
        })
    }

    /// Exposes the prepared command and its directory guards to a test that
    /// spawns the process itself.
    pub fn into_command(self) -> (std::process::Command, IsolatedDirs) { (self.command, self.dirs) }

    /// Runs the sweep and returns its status code and output streams.
    pub fn run(mut self) -> (i32, String, String) {
        let output = self
            .command
            .output()
            .expect("the janitor sweep process runs");
        (
            output.status.code().unwrap_or(1),
            String::from_utf8_lossy(&output.stdout).into_owned(),
            String::from_utf8_lossy(&output.stderr).into_owned(),
        )
    }
}

/// Binds an ephemeral loopback port and releases it, leaving a port that
/// refuses connections.
fn closed_loopback_port() -> std::io::Result<u16> {
    let listener = std::net::TcpListener::bind("127.0.0.1:0")?;
    listener.local_addr().map(|address| address.port())
}
