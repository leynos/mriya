//! Remote command wrapping, including bounded deadlines.
//!
//! The command-string builders, including cache routing, live in [`build`];
//! this module owns the wrapper channel and the classification of its output.

use std::time::{Duration, Instant};

use shell_escape::unix::escape;
use thiserror::Error;

use super::RemoteCommandOutput;

mod build;

pub(crate) use build::{
    ArmCommand,
    arm_targets_command,
    build_arm_command,
    build_remote_command_with_env,
    mount_cache_command,
};
pub use build::{CACHE_SUBDIRECTORIES, create_cache_directories_command};

/// Why releasing the cache volume before cleanup failed.
#[derive(Debug, Error)]
pub(crate) enum CacheReleaseError {
    /// The remote release command ran but did not exit successfully.
    #[error("{detail}")]
    CommandFailed {
        /// Human-readable status description including stderr when present.
        detail: String,
    },
    /// The SSH call itself could not run or was stopped at its deadline.
    #[error("{message}")]
    Transport {
        /// Transport failure rendered by the command runner.
        message: String,
    },
}

/// Builds the shell command that flushes and unmounts the cache volume.
///
/// The mount path is shell-escaped because it is interpolated into the remote
/// command sent over SSH. The command flushes dirty data before unmounting so
/// a successfully released volume is consistent for cleanup to detach.
///
/// For example, `/mriya` yields
/// `sync; if mountpoint -q /mriya; then sudo umount /mriya; fi`, while a path
/// containing spaces is quoted as a single shell word.
#[must_use]
pub(crate) fn release_cache_command(mount_path: &str) -> String {
    let escaped = escape(mount_path.into());
    format!("sync; if mountpoint -q {escaped}; then sudo umount {escaped}; fi")
}

/// Describes a non-success remote status, including trimmed stderr when there
/// is any.
pub(crate) fn remote_status_detail(output: &RemoteCommandOutput) -> String {
    let stderr = output.stderr.trim();
    match (output.exit_code, stderr.is_empty()) {
        (Some(code), true) => format!("remote command exited with status {code}"),
        (Some(code), false) => format!("remote command exited with status {code}: {stderr}"),
        (None, true) => String::from("remote command terminated without an exit status"),
        (None, false) => {
            format!("remote command terminated without an exit status: {stderr}")
        }
    }
}

/// The exit status the bounded wrapper reports when *it* stopped the workload.
///
/// The wrapper writes the workload's own status to a marker file before it
/// exits, so a workload that chooses any status, including this one, is still
/// recorded as the workload's status. Only a timeout that killed the wrapper's
/// shell leaves no status file; that case is reported as this status plus a
/// nonce marker on standard error, which the caller checks against the nonce
/// it generated.
pub(crate) const WRAPPER_TIMEOUT_EXIT_STATUS: i32 = 251;

/// The prefix of the standard-error line the bounded wrapper prints.
///
/// The status alone would collide with a workload that chooses the same
/// number, and so would fixed text a workload could copy. Each wrapper is
/// therefore given a random nonce, which it prints only on its own exit path;
/// the nonce is not part of the workload's command text, so a workload cannot
/// print it. The caller compares the marker it generated with the command it
/// sent and trusts only the wrapper's own channel.
pub(crate) const DEADLINE_MARKER_PREFIX: &str = "mriya: command lifetime exceeded ";

/// The prefix of the wrapper's own failure marker.
pub(crate) const WRAPPER_FAILURE_MARKER_PREFIX: &str = "mriya: deadline wrapper failed ";

/// The wrapper result a built command can produce, with its marker nonces.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct WrapperChannel {
    /// The command text to send.
    pub(crate) command: String,
    /// The exact marker line a deadline stop prints.
    pub(crate) deadline_marker: String,
    /// The exact marker line a wrapper failure prints.
    pub(crate) failure_marker: String,
}

/// The exit status and standard error of one command.
#[derive(Clone, Copy)]
pub struct CommandResult<'a> {
    /// Exit status, when the process reported one.
    pub code: Option<i32>,
    /// Captured standard error.
    pub stderr: &'a str,
}

impl WrapperChannel {
    /// Classifies one result produced by this wrapper.
    pub fn classify(&self, result: CommandResult<'_>) -> crate::sync::WrapperOutcome {
        let CommandResult { code, stderr } = result;
        // Only the wrapper's own nonce is trusted; the status alone is not
        // enough because a workload can choose any status it likes. A marker
        // must occupy a whole line, because a workload can echo its ancestor's
        // arguments (which contain the nonce) without ever reaching the
        // wrapper's own exit path. Each marker also needs the status the
        // wrapper reports on that path, so a workload that exits with the
        // other sentinel and prints the text still runs normally.
        let carries =
            |marker: &str| !marker.is_empty() && stderr.lines().any(|line| line == marker);
        if code == Some(WRAPPER_FAILURE_EXIT_STATUS) && carries(&self.failure_marker) {
            return crate::sync::WrapperOutcome::WrapperFailed;
        }
        if code == Some(WRAPPER_TIMEOUT_EXIT_STATUS) && carries(&self.deadline_marker) {
            return crate::sync::WrapperOutcome::DeadlineExceeded;
        }
        crate::sync::WrapperOutcome::WorkloadFinished
    }
}

/// The exit status reported when the wrapper itself could not run the workload.
pub(crate) const WRAPPER_FAILURE_EXIT_STATUS: i32 = 252;

/// Wraps a command with no deadline, so every result is a workload result.
pub(crate) fn unbounded_channel(command: &str) -> WrapperChannel {
    WrapperChannel {
        command: command.to_owned(),
        deadline_marker: String::new(),
        failure_marker: String::new(),
    }
}

/// Builds a bounded command together with the markers it prints.
pub(crate) fn wrapper_channel(command: &str, deadline: Instant) -> WrapperChannel {
    let nonce = uuid::Uuid::new_v4().simple().to_string();
    let deadline_marker = format!("{DEADLINE_MARKER_PREFIX}{nonce}");
    let failure_marker = format!("{WRAPPER_FAILURE_MARKER_PREFIX}{nonce}");
    let markers = MarkerPair {
        deadline: &deadline_marker,
        failure: &failure_marker,
    };
    let wrapped = bounded_command_inner(command, deadline, &markers);
    WrapperChannel {
        command: wrapped,
        deadline_marker,
        failure_marker,
    }
}

/// The two marker lines one wrapper prints.
#[derive(Clone, Copy)]
struct MarkerPair<'a> {
    /// Marker printed on a deadline stop.
    deadline: &'a str,
    /// Marker printed when the wrapper itself failed.
    failure: &'a str,
}

/// Returns the watchdog duration and `timeout` invocation for one budget.
///
/// The watchdog must record that the timer fired before `timeout` acts, so a
/// 137 can be distinguished from an externally killed guest. In the TERM
/// branch it fires when the TERM is sent, five seconds before the KILL; in
/// the KILL-only branch it is advanced slightly so this shell's watchdog is
/// not racing `timeout` itself.
fn timeout_invocation(remaining: Duration) -> (String, String) {
    let term = if remaining > Duration::from_secs(5) {
        remaining
            .checked_sub(Duration::from_secs(5))
            .unwrap_or(Duration::ZERO)
    } else {
        remaining
    };
    let timer_duration = if remaining > Duration::from_secs(5) {
        term
    } else {
        remaining.saturating_sub(Duration::from_millis(50))
    };
    let timer = timeout_duration(timer_duration);
    let timeout = if remaining > Duration::from_secs(5) {
        format!(
            "timeout --signal=TERM --kill-after=5s {}",
            timeout_duration(term)
        )
    } else {
        format!("timeout --signal=KILL {}", timeout_duration(remaining))
    };
    (timer, timeout)
}

/// Rounds a duration up to a whole millisecond GNU `timeout` can accept.
///
/// GNU `timeout 0` disables the timer rather than expiring immediately, so a
/// budget that would round down to zero becomes one millisecond instead of
/// silently removing the bound.
fn timeout_duration(duration: Duration) -> String {
    let milliseconds = u64::try_from(duration.as_millis())
        .unwrap_or(u64::MAX)
        .max(1);
    let rounded = Duration::from_millis(milliseconds);
    format!("{}.{:03}s", rounded.as_secs(), rounded.subsec_millis())
}

/// Builds the wrapper text for one deadline and marker pair.
///
/// The wrapper keeps three independent pieces of evidence apart: the
/// workload's own status file, a timer file the watchdog writes only when the
/// deadline fires, and the wrapper's markers. A status of 124 is always the
/// timer; 137 is the timer only when the timer file exists, because an
/// externally killed guest also reports 137.
fn bounded_command_inner(command: &str, deadline: Instant, markers: &MarkerPair<'_>) -> String {
    let deadline_marker = markers.deadline;
    let failure_marker = markers.failure;
    let remaining = deadline
        .checked_duration_since(Instant::now())
        .unwrap_or(Duration::ZERO);
    if remaining.is_zero() {
        return format!(
            "printf '\n%s\n' '{deadline_marker}' >&2; exit {WRAPPER_TIMEOUT_EXIT_STATUS}"
        );
    }
    let (timer, timeout) = timeout_invocation(remaining);
    // The workload text is passed as a positional argument rather than
    // interpolated into the inner script, so its own quoting survives. The
    // inner shell consumes every positional argument before `eval`, so a
    // workload that inspects `$#`, `$@` or `$1` sees what it would see
    // without a wrapper. The wrapper trusts its own status and timer files
    // only: a marker line alone would let a workload that prints the same
    // text masquerade as a deadline stop.
    format!(
        concat!(
            "__mriya_dir=$(mktemp -d) || {{ printf '\\n%s\\n' '{failure}' >&2; exit {failure_status}; }}; ",
            "__mriya_marker=\"$__mriya_dir/status\"; __mriya_pg=\"$__mriya_dir/pgid\"; ",
            "__mriya_timer=\"$__mriya_dir/timer\"; ",
            "( __mriya_sleep=; ",
            "trap 'kill \"$__mriya_sleep\" 2>/dev/null; exit 0' TERM; ",
            "sleep {timer} & __mriya_sleep=$!; wait \"$__mriya_sleep\"; ",
            ": > \"$__mriya_timer\" ) </dev/null >/dev/null 2>&1 & __mriya_watchdog=$!; ",
            "{timeout} \"${{SHELL:-/bin/sh}}\" -c '",
            "__mriya_cmd=$1; shift; ps -o pgid= -p $$ > \"$1\" 2>/dev/null; shift; ",
            "__mriya_marker_path=$1; shift; ( eval \"$__mriya_cmd\" ); __mriya_status=$?; ",
            "printf %s \"$__mriya_status\" > \"$__mriya_marker_path\"; exit \"$__mriya_status\"' ",
            "_ {command} \"$__mriya_pg\" \"$__mriya_marker\"; ",
            "__mriya_wrapper=$?; kill \"$__mriya_watchdog\" 2>/dev/null; ",
            "wait \"$__mriya_watchdog\" 2>/dev/null; ",
            "__mriya_pgid=$(tr -d ' ' < \"$__mriya_pg\" 2>/dev/null); ",
            "case \"$__mriya_wrapper\" in 124|137) if [ -n \"$__mriya_pgid\" ]; then ",
            "kill -KILL -\"$__mriya_pgid\" 2>/dev/null; __mriya_n=0; ",
            "while kill -0 -\"$__mriya_pgid\" 2>/dev/null && [ \"$__mriya_n\" -lt 50 ]; do ",
            "sleep 0.1; __mriya_n=$((__mriya_n + 1)); done; fi;; esac; ",
            "if [ -s \"$__mriya_marker\" ]; then ",
            "__mriya_status=$(cat \"$__mriya_marker\"); ",
            "rm -rf \"$__mriya_dir\"; exit \"$__mriya_status\"; fi; ",
            "__mriya_fired=0; [ -f \"$__mriya_timer\" ] && __mriya_fired=1; ",
            "rm -rf \"$__mriya_dir\"; ",
            "if [ \"$__mriya_wrapper\" = 124 ] || ",
            "{{ [ \"$__mriya_wrapper\" = 137 ] && [ \"$__mriya_fired\" -eq 1 ]; }}; then ",
            "printf '\\n%s\\n' '{marker}' >&2; exit {timeout_status}; fi; ",
            "case \"$__mriya_wrapper\" in ",
            "125|126|127) printf '\\n%s\\n' '{failure}' >&2; exit {failure_status};; ",
            "*) exit \"$__mriya_wrapper\";; esac"
        ),
        failure = failure_marker,
        failure_status = WRAPPER_FAILURE_EXIT_STATUS,
        timer = timer,
        timeout = timeout,
        command = escape(command.into()),
        marker = deadline_marker,
        timeout_status = WRAPPER_TIMEOUT_EXIT_STATUS,
    )
}
