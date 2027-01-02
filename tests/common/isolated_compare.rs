//! An isolated `mriya compare` invocation for binary-level tests.
//!
//! The command shares the isolation and binary-selection rules of the
//! `mriya run` helper, but the caller supplies the complete argument list. A
//! scenario must choose an input that fails before provisioning; compare
//! validates pairs, arms and the command before staging, and staging happens
//! before any provider call.

use std::{io, process::Output};

/// One `mriya compare` invocation isolated from the machine.
pub struct IsolatedCompare {
    command: assert_cmd::Command,
    _isolation: crate::isolated_cli::Isolation,
}

impl IsolatedCompare {
    /// Runs `compare` with `args`.
    ///
    /// # Errors
    ///
    /// Returns the failure to spawn the binary or to collect its output.
    pub fn execute(mut self, args: &[&str]) -> io::Result<Output> {
        self.command.args(args);
        self.command.output()
    }
}

/// Creates an isolated `mriya compare` command.
///
/// # Errors
///
/// Returns an error when the binary cannot be built or an isolation directory
/// cannot be created.
pub fn isolated_compare_command(
    environment: &crate::isolated_cli::RunEnvironment<'_>,
) -> anyhow::Result<IsolatedCompare> {
    isolated_compare_command_with_selector(environment, None)
}

/// Creates an isolated `mriya compare` command whose `MRIYA_CONFIG_PATH` names
/// `selector`.
///
/// `Some` replaces the valid empty fixture file with a caller-chosen path, so
/// a suite can exercise a selector that must fail before provisioning. `None`
/// keeps the fixture file.
///
/// # Errors
///
/// Returns an error when the binary cannot be built or an isolation directory
/// cannot be created.
pub fn isolated_compare_command_with_selector(
    environment: &crate::isolated_cli::RunEnvironment<'_>,
    selector: Option<&std::ffi::OsStr>,
) -> anyhow::Result<IsolatedCompare> {
    let (mut command, isolation) =
        crate::isolated_cli::isolated_base_command(environment, "compare")?;
    if let Some(path) = selector {
        command.env("MRIYA_CONFIG_PATH", path);
    }
    if let Some(home) = environment.home {
        command.env("HOME", home);
    }
    for (key, value) in environment.variables {
        command.env(key, value);
    }
    Ok(IsolatedCompare {
        command,
        _isolation: isolation,
    })
}
