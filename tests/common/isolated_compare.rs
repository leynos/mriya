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
    let (command, isolation) = crate::isolated_cli::isolated_base_command(environment, "compare")?;
    Ok(IsolatedCompare {
        command,
        _isolation: isolation,
    })
}
