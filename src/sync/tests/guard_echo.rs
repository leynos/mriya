//! Token-echoing runner for verified-cache guard classification tests.
//!
//! The runner imitates the guard's protocol records and workload output so
//! tests can verify classification without a real SSH connection.

use std::{
    ffi::OsString,
    sync::{Arc, Mutex},
};

use super::super::*;

/// The command text extracted from the last SSH argument.
#[derive(Clone, Copy)]
struct CommandText<'a>(&'a str);

/// A complete per-invocation guard marker.
#[derive(Clone, Copy)]
struct Marker<'a>(&'a str);

/// A marker prefix used to extract one session token from a command.
#[derive(Clone, Copy)]
struct MarkerPrefix(&'static str);

/// The length of the simple UUID suffix in a guard token.
pub(super) const GUARD_TOKEN_ID_LEN: usize = 32;
/// Prefix the guard uses for its per-invocation refusal token.
pub(super) const GUARD_TOKEN_PREFIX: &str = "MRIYA_CACHE_GUARD=refused:";
/// Prefix the guard uses for its started marker.
pub(super) const GUARD_STARTED_PREFIX: &str = "MRIYA_CACHE_GUARD=started:";
/// Unterminated stderr an SSH startup file can emit before the command runs.
const UNTERMINATED_SSH_STDERR: &str = "notice: ssh rc banner";

/// Simulated SSH startup and workload stderr around the protocol record.
#[derive(Clone, Copy, Debug)]
pub(super) enum StartupStderr {
    /// Neither startup nor workload writes stderr.
    Empty,
    /// Startup output ends with a newline and workload stderr follows.
    Terminated,
    /// Startup output ends without a newline and workload stderr follows.
    Unterminated,
}

impl StartupStderr {
    /// Returns the startup bytes written before the guard protocol record.
    const fn banner(self) -> &'static str {
        match self {
            Self::Empty => "",
            Self::Terminated => "notice: ssh rc banner\n",
            Self::Unterminated => UNTERMINATED_SSH_STDERR,
        }
    }

    /// Returns the workload stderr written after the guard protocol record.
    const fn workload(self) -> &'static str {
        match self {
            Self::Empty => "",
            Self::Terminated | Self::Unterminated => "workload-err\n",
        }
    }
}

/// The outcome the echo runner imitates.
#[derive(Clone, Copy, Debug)]
pub(super) enum EchoOutcome {
    /// The guard refused before the workload started.
    GuardRefusal,
    /// The guard started the workload, which exited with this status.
    Workload(i32),
    /// A workload that echoes the session's started marker on both streams.
    WorkloadEchoingStarted(i32),
    /// The guard refused after SSH logged the sent command containing both
    /// marker literals.
    GuardRefusalEchoingCommand,
    /// The guard refused after an SSH startup file wrote stderr without a
    /// newline.
    GuardRefusalAfterUnterminatedStderr,
    /// The guard started after an SSH startup file wrote stderr without a
    /// newline, and the workload echoed the refusal token before exiting.
    WorkloadPrintingRefusalAfterUnterminatedStderr(i32),
    /// The guard started between simulated SSH startup and workload stderr.
    WorkloadWithStartup(StartupStderr),
}

impl EchoOutcome {
    /// Returns the exit status the simulated remote command reports.
    const fn status(self) -> i32 {
        match self {
            Self::GuardRefusal
            | Self::GuardRefusalEchoingCommand
            | Self::GuardRefusalAfterUnterminatedStderr => {
                super::super::remote_command::CACHE_GUARD_REFUSAL_STATUS
            }
            Self::Workload(status)
            | Self::WorkloadEchoingStarted(status)
            | Self::WorkloadPrintingRefusalAfterUnterminatedStderr(status) => status,
            Self::WorkloadWithStartup(_) => 0,
        }
    }

    /// Reports whether the guard's started marker precedes the workload output.
    const fn is_started(self) -> bool {
        matches!(
            self,
            Self::Workload(_)
                | Self::WorkloadEchoingStarted(_)
                | Self::WorkloadPrintingRefusalAfterUnterminatedStderr(_)
                | Self::WorkloadWithStartup(_)
        )
    }

    /// Reports whether the workload echoes the started marker on both streams.
    const fn echoes_started(self) -> bool { matches!(self, Self::WorkloadEchoingStarted(_)) }

    /// Reports whether SSH debug output echoes the sent command before refusal.
    const fn echoes_command(self) -> bool { matches!(self, Self::GuardRefusalEchoingCommand) }

    /// Reports whether the simulated stream begins with unterminated stderr.
    const fn has_unterminated_prefix(self) -> bool {
        matches!(
            self,
            Self::GuardRefusalAfterUnterminatedStderr
                | Self::WorkloadPrintingRefusalAfterUnterminatedStderr(_)
        )
    }

    /// Builds the simulated standard output and standard error.
    fn output(
        self,
        command: CommandText<'_>,
        token: Marker<'_>,
        started: Marker<'_>,
    ) -> (String, String) {
        if self.is_started() {
            self.started_output(command, token, started)
        } else {
            self.refusal_output(command, token)
        }
    }

    /// Builds output for a guard that refused before the workload ran.
    fn refusal_output(self, command: CommandText<'_>, token: Marker<'_>) -> (String, String) {
        let separator = marker_separator(command, token);
        let stderr = if self.echoes_command() {
            format!(
                "debug1: Sending command: {command}\n{separator}{token}",
                command = command.0,
                token = token.0
            )
        } else if self.has_unterminated_prefix() {
            format!(
                "{UNTERMINATED_SSH_STDERR}{separator}{token}\n",
                token = token.0
            )
        } else {
            format!("{separator}{token}", token = token.0)
        };
        (String::new(), stderr)
    }

    /// Builds output for a guard that started the workload.
    fn started_output(
        self,
        command: CommandText<'_>,
        token: Marker<'_>,
        started: Marker<'_>,
    ) -> (String, String) {
        let separator = marker_separator(command, started);
        let started_text = started.0;
        let token_text = token.0;
        if let Self::WorkloadWithStartup(startup) = self {
            (
                String::new(),
                format!(
                    "{banner}{separator}{started_text}\n{workload}",
                    banner = startup.banner(),
                    workload = startup.workload()
                ),
            )
        } else if self.echoes_started() {
            (
                format!("{started_text}\n"),
                format!("{separator}{started_text}\n{started_text}\n"),
            )
        } else if self.has_unterminated_prefix() {
            (
                String::new(),
                format!("{UNTERMINATED_SSH_STDERR}{separator}{started_text}\n{token_text}\n"),
            )
        } else {
            (
                String::new(),
                format!("{separator}{started_text}\n{token_text}"),
            )
        }
    }
}

/// Literal printf format the guard must use to frame a marker on a fresh line.
///
/// Kept independent of the production constant so losing the leading newline
/// in the command cannot hide behind a matching test expectation.
const EXPECTED_MARKER_PRINTF: &str = "printf '\\n%s\\n' ";

/// Returns the separator the guard command prints before `marker`.
///
/// The simulated output follows the framing embedded in the command so these
/// tests fail if the guard stops printing markers on fresh lines.
fn marker_separator(command: CommandText<'_>, marker: Marker<'_>) -> &'static str {
    let escaped_marker = shell_escape::unix::escape(marker.0.into());
    let framed = format!("{EXPECTED_MARKER_PRINTF}{escaped_marker}");
    assert!(
        command.0.contains(&framed),
        "the guard must print {marker} on a fresh line; command: {command}",
        marker = marker.0,
        command = command.0
    );
    "\n"
}

/// A runner that echoes the command's markers and reports a configured status.
///
/// It imitates both the verified-cache guard refusing to start and a workload
/// that copies the session token out of its command line and prints it after
/// the guard has started.
#[derive(Clone, Debug)]
pub(super) struct TokenEchoRunner {
    /// Token observed in the last command, including its UUID suffix.
    token: Arc<Mutex<Option<String>>>,
    /// Complete remote command observed in the last call.
    command: Arc<Mutex<Option<String>>>,
    /// Outcome the runner imitates.
    outcome: EchoOutcome,
}

impl TokenEchoRunner {
    /// Builds an echo runner with no observed token yet.
    pub(super) fn new(outcome: EchoOutcome) -> Self {
        Self {
            token: Arc::new(Mutex::new(None)),
            command: Arc::new(Mutex::new(None)),
            outcome,
        }
    }

    /// Returns the token captured from the command, if one was run.
    pub(super) fn token(&self) -> String {
        self.token
            .lock()
            .expect("the token capture should not be poisoned")
            .clone()
            .expect("the command must have carried a token")
    }

    /// Returns the complete remote command observed in the last call.
    pub(super) fn command(&self) -> String {
        self.command
            .lock()
            .expect("the command capture should not be poisoned")
            .clone()
            .expect("a command must have been run")
    }
}

impl CommandRunner for TokenEchoRunner {
    fn run(&self, _program: &str, args: &[OsString]) -> Result<CommandOutput, SyncError> {
        let command = args
            .last()
            .map_or_else(String::new, |arg| arg.to_string_lossy().into_owned());
        let command_text = CommandText(&command);
        let token = extract_marker(command_text, MarkerPrefix(GUARD_TOKEN_PREFIX));
        let started = extract_marker(command_text, MarkerPrefix(GUARD_STARTED_PREFIX));
        *self
            .token
            .lock()
            .expect("the token capture should not be poisoned") = Some(token.clone());
        let (stdout, stderr) = self
            .outcome
            .output(command_text, Marker(&token), Marker(&started));
        *self
            .command
            .lock()
            .expect("the command capture should not be poisoned") = Some(command);
        Ok(CommandOutput {
            code: Some(self.outcome.status()),
            stdout,
            stderr,
        })
    }
}

/// Extracts the complete per-invocation marker with `prefix` from `command`.
fn extract_marker(command: CommandText<'_>, prefix: MarkerPrefix) -> String {
    let suffix = command
        .0
        .split(prefix.0)
        .nth(1)
        .expect("the guard preamble must embed the requested marker");
    let id: String = suffix.chars().take_while(char::is_ascii_hexdigit).collect();
    format!("{}{id}", prefix.0)
}
