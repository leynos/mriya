//! Shared process observation helpers for real-child sync tests.
//!
//! File and process observations go through capability handles and UTF-8
//! paths, so the helpers follow the repository filesystem policy. The
//! process-existence probe asks Linux `/proc` for the process directory; it is
//! compiled only on Linux, and every test that proves a descendant exited is gated with it.
//! A non-Linux target cannot accidentally pass that assertion through a stub.

#[cfg(target_os = "linux")]
use std::time::{Duration, Instant};

use camino::Utf8Path;
use cap_std::{ambient_authority, fs_utf8::Dir};

/// Waits for `path` to become a regular file before `limit` passes.
///
/// The parent directory is opened as a capability handle, so the observation
/// stays inside the repository's filesystem policy. The final check after the
/// deadline closes the window where the file appears on the last poll.
///
/// # Parameters
///
/// - `path`: absolute path of the file to wait for.
/// - `limit`: maximum time to wait.
///
/// # Returns
///
/// `true` once `path` is a regular file, or `false` when the limit passes
/// first.
#[cfg(target_os = "linux")]
pub(super) fn wait_for_file(path: &Utf8Path, limit: Duration) -> bool {
    let Ok(dir) = open_parent(path) else {
        return false;
    };
    let name = file_name(path);
    let deadline = Instant::now() + limit;
    while Instant::now() < deadline {
        if dir.is_file(name) {
            return true;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    dir.is_file(name)
}

/// Returns whether the recorded path exists as an entry in its parent.
///
/// # Parameters
///
/// - `path`: absolute path to check.
///
/// # Returns
///
/// `true` when the entry exists, or `false` when it is absent or its parent
/// cannot be opened.
pub(super) fn path_exists(path: &Utf8Path) -> bool {
    open_parent(path).is_ok_and(|dir| dir.exists(file_name(path)))
}

/// Reports whether `path` exists as a regular file in its parent directory.
///
/// # Parameters
///
/// - `path`: absolute path to check.
///
/// # Returns
///
/// `true` when the entry is a regular file, or `false` when it is absent, is
/// not a regular file, or its parent cannot be opened.
#[cfg(target_os = "linux")]
pub(super) fn path_is_file(path: &Utf8Path) -> bool {
    open_parent(path).is_ok_and(|dir| dir.is_file(file_name(path)))
}

/// Opens the parent directory of `path` through ambient authority.
fn open_parent(path: &Utf8Path) -> std::io::Result<Dir> {
    let parent = path
        .parent()
        .ok_or_else(|| std::io::Error::other("path has no parent directory"))?;
    Dir::open_ambient_dir(parent, ambient_authority())
}

/// Returns the non-empty file name of `path`.
fn file_name(path: &Utf8Path) -> &str { path.file_name().unwrap_or(path.as_str()) }

/// Reports whether Linux still lists `pid` in `/proc`.
///
/// `/proc` is opened through a capability handle, like the other process
/// observation in this module, so no ambient path probe is used. Only
/// compiled on Linux, where `/proc` exists; its callers are gated the same
/// way.
///
/// # Errors
///
/// Returns a message when `/proc` cannot be opened. A failed probe is not
/// proof the process is gone, so callers must not treat it as disappearance.
#[cfg(target_os = "linux")]
pub(super) fn pid_exists(pid: u32) -> Result<bool, String> {
    let proc_dir = Dir::open_ambient_dir("/proc", ambient_authority())
        .map_err(|error| format!("opening /proc: {error}"))?;
    Ok(proc_dir.exists(pid.to_string().as_str()))
}

/// Reads `path` as UTF-8 text through its parent directory's capability.
///
/// # Parameters
///
/// - `path`: absolute path of the file to read.
///
/// # Returns
///
/// The file contents.
///
/// # Errors
///
/// Returns a message when the parent directory cannot be opened or the file
/// cannot be read.
#[cfg(target_os = "linux")]
pub(super) fn read_text(path: &Utf8Path) -> Result<String, String> {
    let dir = open_parent(path)
        .map_err(|error| format!("opening file directory {}: {error}", path.as_str()))?;
    dir.read_to_string(file_name(path))
        .map_err(|error| format!("reading file {}: {error}", path.as_str()))
}

/// Reads the recorded descendant PID through the PID file's parent capability.
///
/// # Parameters
///
/// - `path`: absolute path of the PID file written by the fixture script.
///
/// # Returns
///
/// The numeric process identifier recorded in the file.
///
/// # Errors
///
/// Returns a message when the parent directory cannot be opened, the file
/// cannot be read, or its trimmed contents are not a valid `u32`. Those are
/// fixture failures rather than verdicts about production behaviour.
#[cfg(target_os = "linux")]
pub(super) fn read_pid(path: &Utf8Path) -> Result<u32, String> {
    read_text(path)?
        .trim()
        .parse::<u32>()
        .map_err(|error| format!("decoding PID file {}: {error}", path.as_str()))
}

/// Counts newline-terminated records in the file at `path`.
///
/// The spawn thread appends one PID per line, so counting newlines is stable
/// even if the thread is frozen mid-write and leaves a partial final line.
///
/// # Parameters
///
/// - `path`: absolute path of the log file.
///
/// # Returns
///
/// The number of newline characters currently in the file.
///
/// # Errors
///
/// Returns a message when the file cannot be read.
#[cfg(target_os = "linux")]
pub(super) fn count_lines(path: &Utf8Path) -> Result<usize, String> {
    Ok(read_text(path)?
        .bytes()
        .filter(|byte| *byte == b'\n')
        .count())
}

/// Waits until the file at `path` holds at least `wanted` lines before `limit`.
///
/// # Parameters
///
/// - `path`: absolute path of the log file.
/// - `wanted`: minimum line count that must appear.
/// - `limit`: maximum time to wait.
///
/// # Returns
///
/// `true` once the file holds at least `wanted` lines, or `false` when the
/// limit passes first.
///
/// # Errors
///
/// Returns a message when the file exists but cannot be read.
#[cfg(target_os = "linux")]
pub(super) fn wait_for_lines(
    path: &Utf8Path,
    wanted: usize,
    limit: Duration,
) -> Result<bool, String> {
    let deadline = Instant::now() + limit;
    while Instant::now() < deadline {
        if path_exists(path) && count_lines(path)? >= wanted {
            return Ok(true);
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    Ok(path_exists(path) && count_lines(path)? >= wanted)
}

/// Lists the direct children of `parent` from Linux `/proc`.
///
/// Each process directory under `/proc` exposes its parent PID in `stat`, so a
/// test can discover the fixture's process-group leader even when the leader
/// has not published a PID file yet.
///
/// # Parameters
///
/// - `parent`: process identifier whose children are wanted.
///
/// # Returns
///
/// The child process identifiers currently parented by `parent`.
///
/// # Errors
///
/// Returns a message when `/proc` cannot be opened or a process file cannot be
/// parsed. A failed probe is not proof of absence.
#[cfg(target_os = "linux")]
pub(super) fn child_pids(parent: u32) -> Result<Vec<u32>, String> {
    let proc_dir = Dir::open_ambient_dir("/proc", ambient_authority())
        .map_err(|error| format!("opening /proc: {error}"))?;
    let mut children = Vec::new();
    for entry in proc_dir
        .entries()
        .map_err(|error| format!("listing /proc: {error}"))?
    {
        let listed = entry.map_err(|error| format!("reading /proc entry: {error}"))?;
        let name = listed.file_name().map_err(|error| error.to_string())?;
        let Ok(pid) = name.parse::<u32>() else {
            continue;
        };
        if parent_of(&proc_dir, &name)? == Some(parent) {
            children.push(pid);
        }
    }
    Ok(children)
}

/// Reads the parent PID of the process named `name` under `proc_dir`.
///
/// # Parameters
///
/// - `proc_dir`: capability handle on `/proc`.
/// - `name`: numeric process directory name.
///
/// # Returns
///
/// The parent PID, or `None` when the process exited between listing and read.
///
/// # Errors
///
/// Returns a message when the `stat` file cannot be read or parsed.
#[cfg(target_os = "linux")]
fn parent_of(proc_dir: &Dir, name: &str) -> Result<Option<u32>, String> {
    let stat = match proc_dir.read_to_string(format!("{name}/stat")) {
        Ok(stat) => stat,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(format!("reading /proc/{name}/stat: {error}")),
    };
    let after_name = stat
        .rfind(')')
        .and_then(|index| stat.get(index + 1..))
        .ok_or_else(|| format!("malformed /proc/{name}/stat"))?;
    let mut fields = after_name.split_whitespace();
    // The state field follows the command name; the parent PID follows state.
    let _state = fields.next();
    let parent = fields
        .next()
        .ok_or_else(|| format!("missing parent in /proc/{name}/stat"))?;
    parent
        .parse::<u32>()
        .map(Some)
        .map_err(|error| format!("decoding parent in /proc/{name}/stat: {error}"))
}

/// Returns how many threads `pid` currently has in `/proc/<pid>/task`.
///
/// # Parameters
///
/// - `pid`: process identifier to inspect.
///
/// # Returns
///
/// The number of task directories under `/proc/<pid>/task`, or zero when the
/// process is gone.
///
/// # Errors
///
/// Returns a message when `/proc` cannot be listed.
#[cfg(target_os = "linux")]
pub(super) fn thread_count(pid: u32) -> Result<usize, String> {
    let proc_dir = Dir::open_ambient_dir("/proc", ambient_authority())
        .map_err(|error| format!("opening /proc: {error}"))?;
    let task_dir = match proc_dir.open_dir(format!("{pid}/task")) {
        Ok(dir) => dir,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(0),
        Err(error) => return Err(format!("opening /proc/{pid}/task: {error}")),
    };
    let mut count = 0;
    for entry in task_dir
        .entries()
        .map_err(|error| format!("listing /proc/{pid}/task: {error}"))?
    {
        let _listed = entry.map_err(|error| format!("reading /proc/{pid}/task entry: {error}"))?;
        count += 1;
    }
    Ok(count)
}

/// Reports whether every thread of `pid` is stopped (`T` or `t` state).
///
/// A timeout path stops the helper before discovering its fixture groups, so
/// the helper cannot start a new fixture in the window between discovery and
/// termination. Checking every task under `/proc/<pid>/task` confirms the
/// group-stop completed for all threads, not only the thread-group leader;
/// another runnable thread could otherwise still start a fixture after
/// discovery.
///
/// # Parameters
///
/// - `pid`: process identifier to inspect.
///
/// # Returns
///
/// `true` when `/proc` reports at least one thread and every live thread is
/// stopped.
///
/// # Errors
///
/// Returns a message when `/proc` cannot be read or parsed. A failed probe is
/// not proof of a stopped process.
#[cfg(target_os = "linux")]
pub(super) fn pid_is_stopped(pid: u32) -> Result<bool, String> {
    let proc_dir = Dir::open_ambient_dir("/proc", ambient_authority())
        .map_err(|error| format!("opening /proc: {error}"))?;
    let name = pid.to_string();
    let task_dir = match proc_dir.open_dir(format!("{name}/task")) {
        Ok(dir) => dir,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(format!("opening /proc/{name}/task: {error}")),
    };
    let mut checked = false;
    for entry in task_dir
        .entries()
        .map_err(|error| format!("listing /proc/{name}/task: {error}"))?
    {
        let listed = entry.map_err(|error| format!("reading /proc/{name}/task entry: {error}"))?;
        let tid = listed.file_name().map_err(|error| error.to_string())?;
        let stat = match task_dir.read_to_string(format!("{tid}/stat")) {
            Ok(stat) => stat,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => return Err(format!("reading /proc/{name}/task/{tid}/stat: {error}")),
        };
        let state = stat
            .rfind(')')
            .and_then(|index| stat.get(index + 1..))
            .and_then(|rest| rest.split_whitespace().next())
            .ok_or_else(|| format!("missing state in /proc/{name}/task/{tid}/stat"))?;
        if !matches!(state, "T" | "t") {
            return Ok(false);
        }
        checked = true;
    }
    Ok(checked)
}

/// Waits for a stopped descendant to leave the Linux process table.
///
/// The group signal is delivered asynchronously, so a descendant may still be
/// visible for a moment after the runner returns. Only compiled on Linux; all
/// callers are gated the same way so a non-Linux host does not silently pass.
///
/// # Parameters
///
/// - `pid`: descendant process identifier recorded by the fixture.
///
/// # Errors
///
/// Returns a message when the process is still present after the two-second
/// limit.
#[cfg(target_os = "linux")]
pub(super) fn wait_for_pid_gone(pid: u32) -> Result<(), String> {
    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        if !pid_exists(pid)? {
            return Ok(());
        }
        if Instant::now() >= deadline {
            return Err(format!("the descendant {pid} must be gone after the stop"));
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}
