//! An isolated `mriya run` invocation, shared by the CLI suites.
//!
//! The binary under test is the one `cargo build --bin mriya` produces with no
//! features, so these suites observe the code a user receives. Isolation is
//! two-sided: the child inherits none of the test process's environment, and
//! every run is stopped before `backend.create` by an argument the CLI
//! rejects. A suite therefore cannot reach Scaleway, however it is configured.

use std::{ffi::OsStr, io, process::Output};

pub(crate) use super::isolated_binary::{CliOutput, DEFAULT_IMAGE_LABEL, Isolation};

/// The remote-command argument that stops every isolated run.
///
/// It contains a real tab, which `mriya`'s argument validation rejects before
/// the backend can create anything. Appending it is what makes the suites fail
/// closed: forgetting to add an override or a cloud-init file produces a
/// diagnostic, never a billable instance.
const PROVISIONING_STOP_ARGUMENT: &str = "fail\tclosed";

/// Describes how one isolated `mriya run` is built.
///
/// The field names state what a suite is varying; everything not named here is
/// fixed by the isolation itself.
pub struct RunEnvironment<'a> {
    /// The instance type the suite treats as the configured default.
    pub default_instance_type: &'a str,
    /// The image label the suite treats as the configured default.
    pub default_image: &'a str,
    /// A `HOME` override for the child.
    ///
    /// Only a scenario that exercises tilde expansion or an undecodable value
    /// supplies one; otherwise the child sees the isolated temporary home.
    pub home: Option<&'a OsStr>,
    /// Extra variables applied after the isolated values.
    ///
    /// A regression case arms a retired `MRIYA_FAKE_*` control here.
    pub variables: &'a [(&'a str, &'a str)],
}

/// One `mriya run` invocation that cannot reach the machine or the cloud.
///
/// The command starts from an empty environment holding only the isolated
/// values, and completes with [`PROVISIONING_STOP_ARGUMENT`] appended. The
/// temporary directories live here, so they outlive the child process that
/// reads them.
pub struct IsolatedRun {
    command: assert_cmd::Command,
    _isolation: Isolation,
}

impl IsolatedRun {
    /// Runs the CLI with `options` before the remote command.
    ///
    /// The fail-closed argument is appended here rather than by the caller, so
    /// there is no way for a suite to run the binary with a reachable backend.
    ///
    /// # Errors
    ///
    /// Returns the failure to spawn the binary or to collect its output.
    pub fn execute(mut self, options: &[&str]) -> io::Result<Output> {
        self.command.args(options);
        self.command
            .args(["--", "echo", PROVISIONING_STOP_ARGUMENT]);
        self.command.output()
    }
}

/// Creates a `run` command for the ordinary `mriya` binary, isolated from the
/// machine running the tests.
///
/// The child inherits no environment variables. It receives temporary `HOME`,
/// `XDG_CONFIG_HOME` and `XDG_CONFIG_DIRS` directories, an empty configuration
/// file for `MRIYA_CONFIG_PATH`, the dummy Scaleway credentials, the given
/// fixture defaults, and a fresh temporary working directory. Without that
/// isolation a developer's own `mriya.toml` or `SCW_*` variables would change
/// what the binary reads, and an assertion would describe that machine rather
/// than the code.
///
/// # Errors
///
/// Returns an error when the binary cannot be built or an isolation directory
/// cannot be created.
///
/// # Example
///
/// Build an environment, then complete it with [`IsolatedRun::execute`] to
/// observe how the binary handled the options. The invocation stops before
/// provisioning, so only preparation failures are observable.
pub fn isolated_run_command(environment: &RunEnvironment<'_>) -> anyhow::Result<IsolatedRun> {
    isolated_run_command_with_selector(environment, None)
}

/// Creates a `run` command whose `MRIYA_CONFIG_PATH` names `selector`.
///
/// `Some` replaces the valid empty fixture file with a caller-chosen path, so
/// a suite can exercise a selector that must fail before provisioning. `None`
/// keeps the fixture file.
///
/// # Errors
///
/// Returns an error when the binary cannot be built or an isolation directory
/// cannot be created.
///
/// # Example
///
/// A missing selector fails the run and names the path; the same run with
/// `None` proceeds to the fail-closed argument stop.
pub fn isolated_run_command_with_selector(
    environment: &RunEnvironment<'_>,
    selector: Option<&OsStr>,
) -> anyhow::Result<IsolatedRun> {
    let (mut command, isolation) = isolated_base_command(environment, "run")?;
    if let Some(path) = selector {
        command.env("MRIYA_CONFIG_PATH", path);
    }
    if let Some(home) = environment.home {
        command.env("HOME", home);
    }
    for (key, value) in environment.variables {
        command.env(key, value);
    }

    Ok(IsolatedRun {
        command,
        _isolation: isolation,
    })
}

/// Builds the isolated base command for one `mriya` subcommand.
pub(crate) fn isolated_base_command(
    environment: &RunEnvironment<'_>,
    subcommand: &str,
) -> anyhow::Result<(assert_cmd::Command, Isolation)> {
    super::isolated_binary::base_command_with(
        subcommand,
        environment.default_instance_type,
        environment.default_image,
    )
}
