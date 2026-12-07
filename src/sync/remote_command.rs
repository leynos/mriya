//! Remote command wrapping, including optional cache routing.
//!
//! The sync module needs to run remote commands in a predictable working
//! directory and, when a persistent cache volume is mounted, route build caches
//! into that volume. This module centralizes the string-building logic so the
//! top-level sync module remains focused on orchestration.

use std::time::{Duration, Instant};

use camino::Utf8Path;
use shell_escape::unix::escape;

use super::SyncConfig;
use crate::provenance::SourceEnvironment;

/// Subdirectories created under the cache volume mount point.
///
/// These paths correspond to the environment variables exported by the cache
/// routing preamble. Creating them eagerly after mount ensures language
/// toolchains can write immediately without failing due to missing
/// directories.
pub const CACHE_SUBDIRECTORIES: &[&str] = &[
    "cargo",
    "rustup",
    "target",
    "go/pkg/mod",
    "go/build-cache",
    "pip/cache",
    "npm/cache",
    "yarn/cache",
    "pnpm/store",
];

/// Builds a remote command string with an optional cache routing preamble.
///
/// The remote path is shell-escaped, cache exports are prepended when enabled,
/// and the user command is wrapped with a directory change.
/// Builds a remote command with optional source exports before the directory
/// change.
///
/// The exports are the three `MRIYA_SOURCE_*` values. Passing `None` keeps the
/// command byte-for-byte what an ordinary run always sent.
pub(crate) fn build_remote_command_with_env(
    config: &SyncConfig,
    environment: Option<&SourceEnvironment>,
    remote_command: &str,
) -> String {
    let escaped_path = escape(cd_operand(config.remote_path.as_str()).into());
    let environment_preamble = environment.map_or_else(String::new, SourceEnvironment::exports);
    let cache_preamble = cache_routing_preamble(config, None);
    format!("{environment_preamble}{cache_preamble}cd {escaped_path} && {remote_command}")
}

/// Returns a `cd` operand that cannot be resolved through `CDPATH`.
///
/// POSIX `cd` searches `CDPATH` for a relative operand, so `cd work/a` can
/// land outside the SSH user's home even though rsync placed the tree there.
/// A leading `./` keeps the lookup relative to the shell's working directory;
/// absolute paths are already unambiguous.
fn cd_operand(path: &str) -> String {
    if path.starts_with('/') {
        path.to_owned()
    } else {
        format!("./{path}")
    }
}

/// Builds a remote command for one comparison arm.
///
/// The command changes into the arm's own directory and, when cache routing is
/// active, overrides `CARGO_TARGET_DIR` with a path unique to the arm. The rest
/// of the cache exports are shared, so the comparison records that the arms
/// share a cache except for the target directory.
/// The inputs for one comparison arm's remote command.
#[derive(Clone, Copy)]
pub(crate) struct ArmCommand<'a> {
    /// The arm's own remote directory.
    pub(crate) arm_dir: &'a Utf8Path,
    /// The arm-scoped Cargo target directory.
    pub(crate) target_dir: &'a Utf8Path,
    /// The three source exports, when a manifest is being recorded.
    pub(crate) environment: Option<&'a SourceEnvironment>,
    /// The command to run inside the arm directory.
    pub(crate) remote_command: &'a str,
}

/// Builds a remote command for one comparison arm.
pub(crate) fn build_arm_command(config: &SyncConfig, command: ArmCommand<'_>) -> String {
    let escaped_dir = escape(cd_operand(command.arm_dir.as_str()).into());
    let cache_preamble = cache_routing_preamble(config, Some(command.target_dir.as_str()));
    let environment_preamble = command
        .environment
        .map_or_else(String::new, SourceEnvironment::exports);
    format!(
        "{environment_preamble}{cache_preamble}cd {escaped_dir} && {remote}",
        remote = command.remote_command
    )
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
        // enough because a workload can choose any status it likes. An
        // unbounded channel has no markers, and an empty needle must never
        // match every result.
        if !self.failure_marker.is_empty() && stderr.contains(&self.failure_marker) {
            return crate::sync::WrapperOutcome::WrapperFailed;
        }
        if code != Some(WRAPPER_TIMEOUT_EXIT_STATUS) {
            return crate::sync::WrapperOutcome::WorkloadFinished;
        }
        if self.deadline_marker.is_empty() {
            return crate::sync::WrapperOutcome::WorkloadFinished;
        }
        if stderr.contains(&self.deadline_marker) {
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
            "printf '%s\n' '{deadline_marker}' >&2; exit {WRAPPER_TIMEOUT_EXIT_STATUS}"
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
            "__mriya_dir=$(mktemp -d) || {{ printf '%s\\n' '{failure}' >&2; exit {failure_status}; }}; ",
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
            "printf '%s\\n' '{marker}' >&2; exit {timeout_status}; fi; ",
            "case \"$__mriya_wrapper\" in ",
            "125|126|127) printf '%s\\n' '{failure}' >&2; exit {failure_status};; ",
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

/// Builds a shell prefix that exports build cache locations under the
/// volume mount path, but only when the path is a mount point at run time.
///
/// Returns an empty string when cache routing is disabled.
fn cache_routing_preamble(config: &SyncConfig, arm_target: Option<&str>) -> String {
    if !config.route_build_caches {
        return String::new();
    }

    let mount_path = &config.volume_mount_path;
    let escaped_mount = escape(mount_path.as_str().into());

    let exports = [
        ("CARGO_HOME", format!("{mount_path}/cargo")),
        ("RUSTUP_HOME", format!("{mount_path}/rustup")),
        ("CARGO_TARGET_DIR", format!("{mount_path}/target")),
        ("GOMODCACHE", format!("{mount_path}/go/pkg/mod")),
        ("GOCACHE", format!("{mount_path}/go/build-cache")),
        ("PIP_CACHE_DIR", format!("{mount_path}/pip/cache")),
        ("npm_config_cache", format!("{mount_path}/npm/cache")),
        ("YARN_CACHE_FOLDER", format!("{mount_path}/yarn/cache")),
        ("PNPM_STORE_PATH", format!("{mount_path}/pnpm/store")),
    ];

    let mut preamble = String::new();
    preamble.push_str("if mountpoint -q ");
    preamble.push_str(escaped_mount.as_ref());
    preamble.push_str(" 2>/dev/null; then ");
    for (key, value) in exports {
        let export_value = if key == "CARGO_TARGET_DIR" {
            arm_target.map_or(value, str::to_owned)
        } else {
            value
        };
        let escaped_value = escape(export_value.as_str().into());
        preamble.push_str("export ");
        preamble.push_str(key);
        preamble.push('=');
        preamble.push_str(escaped_value.as_ref());
        preamble.push_str("; ");
    }
    preamble.push_str("fi; ");
    preamble
}

/// Builds the shell command that mounts the cache volume and reports its result.
///
/// The command reports the volume's final state, not the mount command's own
/// status: it exits 0 only when the path is a mount point afterwards, whether
/// it already was or a mount made it one. Otherwise it creates the mount point
/// and mounts `/dev/vdb`, then checks the path again. A mount that reports
/// success but leaves the path unmounted is therefore a failure, not a success.
///
/// A failure with status 255 is reported as 1. The SSH client reserves 255 for
/// its own failures, so a remote 255 would be indistinguishable from a broken
/// connection and would hide whether the mount ran at all. Every other failure
/// status is returned unchanged, and a mount that failed while another mount
/// made the path usable is reported as success. Mount stderr is not suppressed,
/// so the process runner forwards it and the captured result carries it.
///
/// When `create_cache_directories` is enabled, the subdirectories are created
/// on either successful path, including an already-mounted volume. Creation is
/// best-effort and never changes the reported status.
#[must_use]
pub(crate) fn mount_cache_command(config: &SyncConfig) -> String {
    let path = escape(config.volume_mount_path.as_str().into());
    let create_dirs = if config.create_cache_directories {
        format!(
            "if [ \"$status\" -eq 0 ]; then {create_dirs}; fi; ",
            create_dirs = create_cache_directories_command(&config.volume_mount_path)
        )
    } else {
        String::new()
    };

    format!(
        concat!(
            "if mountpoint -q {path} 2>/dev/null; then status=0; else ",
            "sudo mkdir -p {path} && sudo mount /dev/vdb {path}; status=$?; ",
            "if mountpoint -q {path} 2>/dev/null; then status=0; ",
            "elif [ \"$status\" -eq 0 ]; then status=1; fi; fi; ",
            "if [ \"$status\" -eq 255 ]; then exit 1; fi; ",
            "{create_dirs}",
            "exit \"$status\""
        ),
        path = path,
        create_dirs = create_dirs
    )
}

/// Builds a shell command that creates all cache subdirectories under the
/// given mount path.
///
/// The command uses `sudo mkdir -p` to create the directory tree idempotently.
/// Sudo is required because the mount point is typically root-owned after
/// mounting, while the SSH user may be non-root (e.g., "ubuntu").
/// Fails silently if the directories cannot be created (the volume may be
/// read-only or the mount may have failed).
///
/// # Example
///
/// ```
/// use mriya::sync::create_cache_directories_command;
///
/// let cmd = create_cache_directories_command("/mriya");
/// assert!(cmd.contains("sudo mkdir -p"));
/// assert!(cmd.contains("/mriya/cargo"));
/// ```
#[must_use]
pub fn create_cache_directories_command(mount_path: &str) -> String {
    let paths: Vec<String> = CACHE_SUBDIRECTORIES
        .iter()
        .map(|sub| {
            let full_path = format!("{mount_path}/{sub}");
            escape(full_path.into()).into_owned()
        })
        .collect();
    format!("sudo mkdir -p {} 2>/dev/null || true", paths.join(" "))
}
