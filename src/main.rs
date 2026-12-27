//! CLI entry point for Mriya.
//!
//! This binary provisions a short-lived Scaleway instance, synchronizes the
//! local workspace via `rsync`, executes a user-supplied command over SSH, and
//! cleans the instance up. The `run` subcommand preserves remote exit codes
//! locally and reports errors on stderr with meaningful exit statuses;
//! `compare` runs two sources alternately on one VM with a provenance manifest,
//! `init` prepares a cache volume, and `recover` finishes any allocation an
//! interrupted command left behind.

use std::{
    ffi::OsString,
    io::{self, Write},
    process,
};

use clap::{Parser, error::Error as ClapError};
use thiserror::Error;

mod cli;
mod cli_args;
mod cli_state;
mod commands;
#[cfg(test)]
mod main_compare_tests;
#[cfg(test)]
mod main_exit_tests;
#[cfg(test)]
mod main_request_tests;
#[cfg(test)]
mod main_tests;
mod parse_failure;
mod signal_handlers;
#[cfg(test)]
mod test_backdoors;

use cli::{Cli, InitCommand, RecoverCommand, RunCommand};
use mriya::{
    AllocationTag,
    CancelHandle,
    Cancellation,
    InitError,
    RunError,
    ScalewayBackendError,
    ScalewayConfig,
};

/// Failure modes of a CLI invocation, each rendered as one line on stderr.
///
/// Most variants lead to exit status 1, a remote command's own exit code is
/// passed through as the process status, and a cancellation exits 130 or 143 so
/// a caller can tell an interruption from a failure.
#[derive(Debug, Error)]
pub(crate) enum CliError {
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
    ///
    /// The error is boxed because it carries the primary failure, cleanup
    /// report, remote output, and notes; inlining it would enlarge every
    /// `Result` in the CLI's error path.
    #[error(
        "remote run failed: {rendered}",
        rendered = mriya::presentation::run::render_run_error(error.as_ref())
    )]
    Run {
        /// The run failure to report, boxed to keep the CLI error small.
        error: Box<RunError<ScalewayBackendError>>,
    },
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
    Init(Box<InitError<ScalewayBackendError>>),
    /// Provenance could not be collected or staged.
    #[error("provenance error: {0}")]
    Provenance(String),
    /// The provenance manifest could not be written.
    #[error("manifest error: {0}")]
    Manifest(String),
}

impl From<RunError<ScalewayBackendError>> for CliError {
    fn from(error: RunError<ScalewayBackendError>) -> Self {
        Self::Run {
            error: Box::new(error),
        }
    }
}

impl From<InitError<ScalewayBackendError>> for CliError {
    fn from(error: InitError<ScalewayBackendError>) -> Self { Self::Init(Box::new(error)) }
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
/// Errors are reported on stderr and become status 1, except a clean
/// cancellation, which keeps the conventional signal status.
///
/// For example, a command that exits 7 yields 7, while an `init` failure
/// prints its message and yields 1. A malformed command line keeps clap's
/// usage exit status and diagnostic, and also writes a partial failure
/// manifest when the line names a manifest destination.
async fn async_main() -> i32 {
    let args: Vec<OsString> = std::env::args_os().collect();
    let cli = match Cli::try_parse_from(&args) {
        Ok(cli) => cli,
        Err(error) => return report_parse_failure(&error, &args),
    };
    let (handle, cancellation) = CancelHandle::channel(mriya::sync::kill_active_children);
    if let Err(error) = signal_handlers::install_signal_handlers(&handle) {
        writeln!(
            io::stderr(),
            "warning: signal handlers are unavailable, so Ctrl+C cannot clean up: {error}"
        )
        .ok();
    }
    let result = match cli {
        Cli::Run(command) => exec_run(command, &cancellation).await,
        Cli::Compare(command) => exec_compare(command, &cancellation).await,
        Cli::Init(command) => exec_init(command, &cancellation).await,
        Cli::Recover(command) => exec_recover(command, &cancellation).await,
    };
    result.unwrap_or_else(|err| {
        report_error(&err);
        exit_code_for(&err)
    })
}

/// Prints clap's diagnostic, records any manifest failure beside it, and
/// returns clap's own exit status.
///
/// For example, a missing command prints clap's error and yields status 2,
/// while `--help` prints to standard output and yields status 0.
fn report_parse_failure(error: &ClapError, args: &[OsString]) -> i32 {
    let manifest_error = parse_failure::record_parse_failure(error, args);
    let printed = error.print();
    if let Some(message) = manifest_error {
        write_error(io::stderr(), &CliError::Manifest(message));
    }
    if let Err(err) = printed {
        writeln!(io::stderr(), "failed to write the CLI diagnostic: {err}").ok();
    }
    error.exit_code()
}

/// Maps a reported failure to the process exit status.
///
/// Cancellation keeps the conventional signal status so a caller can tell an
/// interrupted run from a failed one; every other failure exits 1.
fn exit_code_for(err: &CliError) -> i32 {
    match err {
        CliError::Run { error } => run_exit_code(error.as_ref()),
        CliError::Init(error) => init_exit_code(error.as_ref()),
        _ => 1,
    }
}

/// Returns the signal status of a cancellation whose cleanup completed.
///
/// A cancellation whose cleanup also failed is a failure: the signal status
/// would tell a script the interruption was handled when resources may remain.
fn run_exit_code(error: &RunError<ScalewayBackendError>) -> i32 {
    match error {
        RunError::Cancelled(cancelled) if cancelled.cleanup.is_none() => {
            signal_exit_code(cancelled.signal)
        }
        _ => 1,
    }
}

/// Returns the signal status of an interrupted `init` whose cleanup completed.
const fn init_exit_code(error: &InitError<ScalewayBackendError>) -> i32 {
    match error {
        InitError::Cancelled {
            signal, cleanup, ..
        } if cleanup.is_none() => signal_exit_code(*signal),
        _ => 1,
    }
}

/// Maps a signal to its conventional shell exit status.
///
/// The mapping belongs to the CLI adapter: 130 and 143 are a shell-facing
/// convention, not part of what a signal means to the workflow. The domain
/// signal type deliberately carries no exit status.
const fn signal_exit_code(signal: mriya::Signal) -> i32 {
    match signal {
        mriya::Signal::Interrupt => 130,
        mriya::Signal::Terminate => 143,
    }
}

/// Runs the `run` subcommand.
///
/// For example, the command is handed to [`commands::exec_run`], whose exit
/// status becomes the process status. The cancellation view comes from the
/// channel the signal handlers were installed on.
async fn exec_run(command: RunCommand, cancellation: &Cancellation) -> Result<i32, CliError> {
    commands::exec_run(command, cancellation).await
}

/// Runs the `compare` subcommand.
///
/// For example, a clean comparison yields 0, while a failing invocation
/// returns its own exit code.
async fn exec_compare(
    command: cli::CompareCommand,
    cancellation: &Cancellation,
) -> Result<i32, CliError> {
    commands::exec_compare(command, cancellation).await
}

/// Runs the `init` subcommand.
///
/// For example, a successful init yields 0, while an invalid configuration
/// yields [`CliError::Config`] for the caller to report.
async fn exec_init(command: InitCommand, cancellation: &Cancellation) -> Result<i32, CliError> {
    commands::exec_init(command, cancellation).await
}

/// Runs the `recover` subcommand.
///
/// The process environment and configuration loader are supplied here, the
/// only production entry point, and passed to the command, which takes them
/// as parameters so its seams remain testable. The typed report the command
/// returns is rendered and written here, at the presentation boundary, so the
/// workflow carries no operator wording.
///
/// For example, a state directory holding one verified journal prints what was
/// removed and exits 0, while residual resources exit non-zero.
async fn exec_recover(
    command: RecoverCommand,
    cancellation: &Cancellation,
) -> Result<i32, CliError> {
    let resolutions =
        parse_tagged_resolutions("--resolve-unproven-root", &command.resolve_unproven_root)?;
    let address_resolutions = parse_tagged_resolutions(
        "--resolve-unaccounted-address",
        &command.resolve_unaccounted_address,
    )?;
    let report = cli_state::recover_command(cli_state::RecoverInputs {
        env: &mockable::DefaultEnv,
        load_config: ScalewayConfig::load_without_cli_args,
        cancellation,
        force: command.force,
        root_resolutions: &resolutions,
        address_resolutions: &address_resolutions,
    })
    .await
    .map_err(|failure| match failure {
        cli_state::RecoverError::Cli(error) => error,
        cli_state::RecoverError::Conflict(conflict) => CliError::InvalidOverride {
            field: conflict_flag(&conflict),
            message: mriya::presentation::recovery::render_override_conflict(&conflict),
        },
    })?;
    let mut stdout = io::stdout();
    for event in &report.events {
        write_report_line(
            &mut stdout,
            &mriya::presentation::recovery::render_recovery_event(event),
        );
    }
    Ok(cli_state::recover_exit_code(&report.outcomes))
}

/// Returns the flag that supplied a conflicting recovery resolution.
const fn conflict_flag(conflict: &mriya::recovery::OverrideConflict) -> &'static str {
    match conflict {
        mriya::recovery::OverrideConflict::DuplicateUnprovenRoot { .. } => {
            "--resolve-unproven-root"
        }
        mriya::recovery::OverrideConflict::DuplicateUnaccountedAddress { .. } => {
            "--resolve-unaccounted-address"
        }
    }
}

/// Writes one rendered recovery line, ignoring write failures.
fn write_report_line(target: &mut impl Write, rendered: &str) {
    target.write_all(rendered.as_bytes()).ok();
}

/// Validates the allocation tags in a recover resolution flag.
///
/// The CLI parser keeps each tag as text so the build script can reuse the
/// command definitions without depending on the crate. Each tag is parsed here
/// before any journal is opened.
fn parse_tagged_resolutions<T: Clone>(
    field: &'static str,
    raw: &[(String, T)],
) -> Result<Vec<(AllocationTag, T)>, CliError> {
    raw.iter()
        .map(|(tag_text, resolution)| {
            let tag = AllocationTag::parse(tag_text).ok_or_else(|| CliError::InvalidOverride {
                field,
                message: format!("invalid allocation tag {tag_text}"),
            })?;
            Ok((tag, resolution.clone()))
        })
        .collect()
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
