//! CLI entry point for Mriya.
//!
//! This binary provisions a short-lived Scaleway instance, synchronizes the
//! local workspace via `rsync`, executes a user-supplied command over SSH, and
//! tears the instance down. The `run` subcommand preserves remote exit codes
//! locally and reports errors on stderr with meaningful exit statuses.

#[cfg(test)]
use std::{future::Future, pin::Pin};
use std::{
    io::{self, Write},
    process,
};

use clap::Parser;
use thiserror::Error;
#[cfg(test)]
use tokio::sync::Mutex;

mod cli;
mod cli_args;
mod commands;
#[cfg(test)]
mod main_compare_tests;
#[cfg(test)]
mod main_request_tests;
#[cfg(test)]
mod main_tests;
#[cfg(test)]
mod test_backdoors;

use cli::Cli;
#[cfg(test)]
use cli::{RunCommand, RunOverrides};
#[cfg(test)]
use cli_args::{parse_override, render_remote_command, validate_command_args};
#[cfg(test)]
use commands::{
    apply_instance_overrides_with,
    build_backend_and_request,
    build_backend_and_request_with,
};
use commands::{exec_compare, exec_init, exec_run};
use mriya::{InitError, RunError, ScalewayBackendError};
#[cfg(test)]
use mriya::{InstanceRequest, ScalewayConfig};

/// Failure modes of a CLI invocation, each rendered as one line on stderr.
///
/// Every variant leads to exit status 1; only a remote command's own exit
/// code is passed through as the process status.
#[derive(Debug, Error)]
enum CliError {
    /// Configuration could not be loaded, or the working directory could not be
    /// determined as UTF-8.
    #[error("configuration error: {0}")]
    Config(String),
    /// The backend could not be constructed or could not build a default request.
    #[error("backend error: {0}")]
    Backend(String),
    /// The syncer could not be constructed from its configuration.
    #[error("sync error: {0}")]
    Sync(String),
    /// The remote command finished without reporting an exit code, such as when
    /// it was terminated by a signal.
    #[error("remote command terminated without an exit status")]
    MissingExitCode,
    /// The run workflow failed after validation, from provisioning to teardown.
    #[error("remote run failed: {0}")]
    Run(#[from] RunError<ScalewayBackendError>),
    /// The remote command contains control characters that cannot be passed
    /// safely to the remote shell.
    #[error("invalid command argument: {0}")]
    InvalidCommand(String),
    /// A command-line override was empty or whitespace.
    #[error("invalid override for {field}: {message}")]
    InvalidOverride {
        /// Flag that was overridden, such as `--instance-type`.
        field: &'static str,
        /// Why the value was rejected.
        message: String,
    },
    /// The cloud-init flags were conflicting, empty, or named an unreadable file.
    #[error("invalid cloud-init configuration: {0}")]
    InvalidCloudInit(String),
    /// The `init` workflow failed.
    #[error("init failed: {0}")]
    Init(#[from] InitError<ScalewayBackendError>),
    /// Provenance could not be collected or staged.
    #[error("provenance error: {0}")]
    Provenance(String),
    /// The provenance manifest could not be written.
    #[error("manifest error: {0}")]
    Manifest(String),
}

fn main() {
    // Build the runtime explicitly so runtime construction errors are
    // reported through the usual error path instead of panicking inside the
    // `#[tokio::main]` expansion.
    let exit_code = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime.block_on(async_main()),
        Err(err) => {
            writeln!(io::stderr(), "failed to start async runtime: {err}").ok();
            1
        }
    };

    process::exit(exit_code);
}

/// Parses arguments, dispatches the subcommand, and maps the outcome to a
/// process exit status.
///
/// Errors are reported on stderr and become status 1.
///
/// For example, a command that exits 7 yields 7, while an `init` failure
/// prints its message and yields 1.
async fn async_main() -> i32 {
    let cli = Cli::parse();
    match cli {
        Cli::Run(command) => exec_run(command).await,
        Cli::Compare(command) => exec_compare(command).await,
        Cli::Init(command) => exec_init(command).await,
    }
    .unwrap_or_else(|err| {
        report_error(&err);
        1
    })
}

/// Writes `err` to standard error.
///
/// For example, a configuration failure appears on stderr as one line and the
/// process then exits 1, so a script can detect the failure from the status.
fn report_error(err: &CliError) { write_error(io::stderr(), err); }

/// Writes `err` as a single line to `target`, ignoring write failures so a
/// closed stream cannot mask the original error.
///
/// For example, writing to an open buffer appends `"<message>\n"`, while a
/// writer that fails consumes the error instead of panicking, so the caller
/// still reports the original failure and exits 1.
fn write_error(mut target: impl Write, err: &CliError) { writeln!(target, "{err}").ok(); }

/// Test-only override that intercepts `mriya run` dispatch.
///
/// Compiled only for unit tests, never into a binary. A test installs a hook
/// through `main_tests::dispatch_with_hook`, which sets it before the call and
/// clears it afterwards so one test cannot leak its hook into another; the
/// static starts as `None` and no production code reads it.
#[cfg(test)]
type RunHook =
    dyn Fn(RunCommand) -> Pin<Box<dyn Future<Output = Result<i32, CliError>> + Send>> + Send + Sync;

#[cfg(test)]
static RUN_COMMAND_HOOK: Mutex<Option<Box<RunHook>>> = Mutex::const_new(None);
// weave: run 'weave explain src/main.rs' for per-hunk detail, 'weave check' to verify your
// resolution
