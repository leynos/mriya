//! Builds and exposes the ordinary binary used by CLI tests.
//!
//! The build enables no features, so the binary under test is the one a
//! release packs: a test cannot pass by exercising a test-only code path that
//! production never compiles.

use std::{
    process::{Command, ExitStatus, Output},
    sync::LazyLock,
};

use camino::Utf8PathBuf;
use serde::Deserialize;

/// Describes failures while building the CLI test binary.
#[derive(Debug, thiserror::Error)]
pub(crate) enum BuildError {
    /// Cargo could not be started.
    #[error("failed to start Cargo build: {0}")]
    Spawn(#[source] std::io::Error),
    /// Cargo failed, with both output streams retained for diagnosis.
    #[error("Cargo build failed with status {status}\nstdout:\n{stdout}\nstderr:\n{stderr}")]
    CargoFailed {
        /// The status returned by Cargo.
        status: ExitStatus,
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
    #[error("Cargo build did not report an executable for the mriya binary")]
    MissingExecutable,
}

#[derive(Debug)]
struct TestBinary {
    executable: Utf8PathBuf,
}

impl TestBinary {
    /// Creates a fresh command for one CLI assertion sequence.
    ///
    /// Each caller receives its own argument builder while sharing the cached
    /// executable selected for this test process.
    ///
    /// For example, two calls give separate empty argument lists that invoke
    /// the same executable.
    fn command(&self) -> assert_cmd::Command { assert_cmd::Command::new(&self.executable) }
}

static MRIYA_BIN: LazyLock<Result<TestBinary, BuildError>> = LazyLock::new(build_test_binary);

/// Creates a fresh command for the lazily built `mriya` binary.
///
/// # Examples
///
/// ```rust,no_run
/// let mut command = test_binary::mriya_cmd()?;
/// command.arg("--help");
/// # Ok::<(), &'static test_binary::BuildError>(())
/// ```
pub(crate) fn mriya_cmd() -> Result<assert_cmd::Command, &'static BuildError> {
    MRIYA_BIN.as_ref().map(TestBinary::command)
}

/// Builds the ordinary `mriya` binary using the Cargo executable and
/// the test process's environment, with the calling build's Cargo variables
/// removed so the nested build reuses the warmed dependency graph.
///
/// Cargo's configured target directory and shared cache remain in effect, so
/// the reported executable is the one Cargo actually produced for this build.
///
/// For example, the first `mriya_cmd()` call initializes the cached binary;
/// later calls reuse its executable path.
fn build_test_binary() -> Result<TestBinary, BuildError> {
    // The dependencies are fetched before the tests start, so this build needs
    // no network and must not wait on the index. The command is built and run
    // in one chain so the offline setting is visible where cargo starts.
    let output = configure_build_command(&mut Command::new(env!("CARGO")))
        .output()
        .map_err(BuildError::Spawn)?;

    binary_from_output(&output)
}

/// The arguments of the CLI-test build request.
///
/// No feature is enabled: the tests must exercise the same binary a user
/// receives.
const BUILD_ARGS: [&str; 4] = [
    "build",
    "--bin",
    "mriya",
    "--message-format=json-render-diagnostics",
];

/// Cargo variables supplied by the test process's own compilation.
///
/// A nested Cargo build inherits them from the running test binary and passes
/// them to dependency build scripts, whose `rerun-if-env-changed` fingerprints
/// then differ from a plain `cargo build`. `ring` is one such script, and its
/// rebuilt fingerprint cascades through the TLS and HTTP stack on every
/// alternating nested build. Removing the variables keeps the nested build on
/// the same cached dependency graph as the workspace warm-up.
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

/// Configures a command as the nested Cargo build of the ordinary binary.
///
/// The manifest directory, offline setting, build arguments and the removal of
/// [`CALLING_BUILD_VARIABLES`] are applied together so every route that starts
/// the nested build sees the same environment.
///
/// For example, a command prepared here runs in the repository root with
/// `CARGO_NET_OFFLINE=true` and without the calling crate's `OUT_DIR`.
fn configure_build_command(command: &mut Command) -> &mut Command {
    configure_build_command_with(command, &BUILD_ARGS)
}

/// Applies [`configure_build_command`] with a specific build argument list.
fn configure_build_command_with<'command>(
    command: &'command mut Command,
    args: &[&str],
) -> &'command mut Command {
    command
        .current_dir(env!("CARGO_MANIFEST_DIR"))
        // The dependencies are fetched before the tests start, so this build
        // needs no network and must not wait on the index.
        .env("CARGO_NET_OFFLINE", "true")
        .args(args);
    for variable in CALLING_BUILD_VARIABLES {
        command.env_remove(variable);
    }
    command
}

/// Adds the CLI-test build request to a command and captures its completed
/// process output.
///
/// `Command::output` drains stdout and stderr together, avoiding a pipe-capacity
/// deadlock when Cargo emits a large diagnostic stream. Spawn and build errors
/// remain distinct for callers and tests.
///
/// For example, a missing program returns `Spawn`, while a process that exits
/// unsuccessfully returns `CargoFailed` with both streams retained.
fn build_binary_with_command(command: &mut Command) -> Result<TestBinary, BuildError> {
    let output = configure_build_command(command)
        .output()
        .map_err(BuildError::Spawn)?;

    binary_from_output(&output)
}

/// Converts Cargo's completed build output into the executable it reported.
///
/// Failed builds retain both captured streams for diagnosis; successful stdout
/// must be UTF-8 containing Cargo JSON messages.
///
/// For example, a successful output with a matching binary record yields its
/// reported path; a non-zero status yields `CargoFailed` with captured output.
fn binary_from_output(output: &Output) -> Result<TestBinary, BuildError> {
    if !output.status.success() {
        return Err(BuildError::CargoFailed {
            status: output.status,
            stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
        });
    }

    let stdout = std::str::from_utf8(&output.stdout).map_err(BuildError::InvalidUtf8)?;
    let executable = executable_from_cargo_messages(stdout)?;
    Ok(TestBinary { executable })
}

/// Selects the last reported executable from matching Cargo artefact records.
///
/// The external reason value is Cargo's exact `"compiler-artifact"` string.
/// Every nonempty line is parsed, so malformed later messages remain errors;
/// matching records without an executable leave the last reported one intact.
///
/// For example, if two matching artefacts provide paths, the later path wins;
/// a later matching record without a path leaves that selection unchanged.
fn executable_from_cargo_messages(stdout: &str) -> Result<Utf8PathBuf, BuildError> {
    let mut executable = None;
    for line in stdout.lines().filter(|line| !line.is_empty()) {
        let message: CargoMessage = serde_json::from_str(line)?;
        if is_mriya_binary(&message) {
            executable = message.executable.map(Utf8PathBuf::from).or(executable);
        }
    }

    executable.ok_or(BuildError::MissingExecutable)
}

/// Recognizes a Cargo `"compiler-artifact"` record for the `mriya` binary target.
///
/// For example, reason `"compiler-artifact"`, target `"mriya"`, and kind
/// `"bin"` match, while an `"example"` kind does not.
fn is_mriya_binary(message: &CargoMessage) -> bool {
    message.reason == "compiler-artifact"
        && message.target.as_ref().is_some_and(|target| {
            target.name == "mriya" && target.kind.iter().any(|kind| kind == "bin")
        })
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

#[cfg(test)]
#[path = "test_binary_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "test_binary_properties.rs"]
mod properties;
