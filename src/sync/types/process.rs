//! Process-backed command execution and its stream-forwarding machinery.
//!
//! A bounded child is placed in its own process group so a deadline can stop
//! descendants that hold inherited pipes, not only the direct child.

use std::{
    ffi::OsString,
    io::{BufReader, Read, Write},
    process::{Child, Command, ExitStatus, Stdio},
    thread,
    time::{Duration, Instant},
};

use super::{command::CommandRunner, destination::CommandOutput};
use crate::sync::SyncError;

/// Real command runner that shells out to the host operating system.
#[derive(Clone, Debug, Default)]
pub struct ProcessCommandRunner;

impl CommandRunner for ProcessCommandRunner {
    fn run(&self, program: &str, args: &[OsString]) -> Result<CommandOutput, SyncError> {
        let output = Command::new(program)
            .args(args)
            .output()
            .map_err(|err| SyncError::Spawn {
                program: program.to_owned(),
                message: err.to_string(),
            })?;

        Ok(CommandOutput {
            code: output.status.code(),
            stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
        })
    }

    /// A bounded call uses the same streaming, process-group machinery as
    /// `StreamingCommandRunner`, so the child's output is forwarded while it
    /// runs and the whole group is stopped at the deadline.
    fn run_until(
        &self,
        program: &str,
        args: &[OsString],
        deadline: Instant,
    ) -> Result<CommandOutput, SyncError> {
        run_streaming(program, args, Some(deadline))
    }
}

/// Spawns a thread that copies `reader` to this process's stderr (or stdout)
/// as it arrives while also capturing it.
///
/// The thread returns the captured text, decoded lossily as UTF-8, or a
/// `Spawn` error naming `program` when reading or writing fails.
///
/// The process stream's lock is taken per chunk, never across a blocking read.
/// Holding stdout and stderr locks for the whole forwarder lets two concurrent
/// bounded calls deadlock: each can hold one stream while waiting for the
/// other, and the waiting children then block on full pipes.
pub(super) fn forward_stream(
    reader: impl Read + Send + 'static,
    is_stderr: bool,
    program: &str,
) -> thread::JoinHandle<Result<String, SyncError>> {
    let program_name = program.to_owned();
    thread::spawn(move || {
        let mut buffer = [0_u8; 8192];
        let mut captured = Vec::new();
        let mut buffered_reader = BufReader::new(reader);

        loop {
            let read = buffered_reader
                .read(&mut buffer)
                .map_err(|err| SyncError::Spawn {
                    program: program_name.clone(),
                    message: err.to_string(),
                })?;

            if read == 0 {
                break;
            }

            let (chunk, _) = buffer.split_at(read);
            write_chunk(chunk, is_stderr, &program_name)?;
            captured.extend_from_slice(chunk);
        }

        Ok(String::from_utf8_lossy(&captured).into_owned())
    })
}

/// Writes and flushes one chunk to the selected process stream.
///
/// The lock lives only for this call, so the forwarder never holds a stream
/// lock while waiting for the next read.
fn write_chunk(chunk: &[u8], is_stderr: bool, program: &str) -> Result<(), SyncError> {
    let result = if is_stderr {
        let mut stream = std::io::stderr().lock();
        stream.write_all(chunk).and_then(|()| stream.flush())
    } else {
        let mut stream = std::io::stdout().lock();
        stream.write_all(chunk).and_then(|()| stream.flush())
    };

    result.map_err(|err| SyncError::Spawn {
        program: program.to_owned(),
        message: err.to_string(),
    })
}

/// Join a forwarder thread, mapping panics and stream errors to
/// [`SyncError::Spawn`].
///
/// Returns an empty string when no forwarder was spawned for the stream. With
/// a deadline, the wait is bounded: a descendant that inherited the output
/// pipe can keep it open after the direct child has exited, and joining
/// without a bound would let that descendant hold the attempt past its
/// lifetime.
pub(super) fn join_forwarder(
    handle: Option<thread::JoinHandle<Result<String, SyncError>>>,
    wait: &ForwarderWait<'_>,
) -> Result<String, SyncError> {
    let Some(join_handle) = handle else {
        return Ok(String::new());
    };
    let Some(limit) = wait.deadline else {
        return join_handle
            .join()
            .map_err(|_| forwarder_panicked(wait.program, wait.stream_name))?;
    };
    loop {
        if join_handle.is_finished() {
            // Output collection is part of the attempt: a forwarder that only
            // finishes after the deadline must not turn the attempt into a
            // success, even when the child itself exited in time.
            if completed_in_time(Instant::now(), limit) {
                return join_handle
                    .join()
                    .map_err(|_| forwarder_panicked(wait.program, wait.stream_name))?;
            }
            // The direct child has already been reaped, so its process-group
            // ID may have been reused; signalling it here could stop an
            // unrelated group. Detach the forwarder after a bounded grace
            // instead. A descendant that still holds the pipe can survive this
            // path, which is a leak rather than a wrong-process kill; the
            // cleanup note reports that possibility.
            let (_captured, stop_note) = wait_for_forwarder(join_handle, wait)?;
            return Err(SyncError::DeadlineExceeded {
                program: wait.program.to_owned(),
                stop_note,
            });
        }
        let now = Instant::now();
        if now >= limit {
            // The direct child has already been reaped, so its process-group
            // ID may have been reused; see the branch above.
            let (_captured, stop_note) = wait_for_forwarder(join_handle, wait)?;
            return Err(SyncError::DeadlineExceeded {
                program: wait.program.to_owned(),
                stop_note,
            });
        }
        thread::sleep((limit - now).min(DEADLINE_POLL_INTERVAL));
    }
}

/// The context a bounded forwarder join needs.
pub(super) struct ForwarderWait<'a> {
    /// Command the forwarder belongs to.
    pub(super) program: &'a str,
    /// Which stream the forwarder reads, for the panic message.
    pub(super) stream_name: &'a str,
    /// Absolute deadline the join must not exceed.
    pub(super) deadline: Option<Instant>,
}

/// Waits a short, bounded time for a forwarder after its pipes were closed.
///
/// A forwarder whose pipe is still held open is detached rather than joined:
/// the call has already reached its deadline and must return. Returns the
/// captured output and a cleanup note, which is non-empty when the forwarder
/// had to be detached and a descendant may still hold the pipe.
fn wait_for_forwarder(
    handle: thread::JoinHandle<Result<String, SyncError>>,
    wait: &ForwarderWait<'_>,
) -> Result<(String, String), SyncError> {
    let deadline = Instant::now() + FORWARDER_CLEANUP_GRACE;
    while !handle.is_finished() && Instant::now() < deadline {
        thread::sleep(DEADLINE_POLL_INTERVAL);
    }
    if handle.is_finished() {
        let captured = handle
            .join()
            .map_err(|_| forwarder_panicked(wait.program, wait.stream_name))??;
        return Ok((captured, String::new()));
    }
    Ok((
        String::new(),
        String::from(" (output forwarder did not finish; a descendant may remain alive)"),
    ))
}

/// Builds the error a panicked forwarder reports.
fn forwarder_panicked(program: &str, stream_name: &str) -> SyncError {
    SyncError::Spawn {
        program: program.to_owned(),
        message: format!("{stream_name} forwarder panicked"),
    }
}

/// How often a deadline-bounded wait checks whether its child has exited.
const DEADLINE_POLL_INTERVAL: Duration = Duration::from_millis(5);

/// How long a forwarder is given to finish after its process group is killed.
const FORWARDER_CLEANUP_GRACE: Duration = Duration::from_secs(1);

/// Runs a child, forwarding its streams, and waits for it.
///
/// With a deadline, the child is killed once the deadline passes, so the wait
/// cannot outlive the caller's budget even when the child never exits. The
/// bound is checked before spawning as well, so a phase that has already spent
/// its budget starts no process at all.
pub(super) fn run_streaming(
    program: &str,
    args: &[OsString],
    deadline: Option<Instant>,
) -> Result<CommandOutput, SyncError> {
    if deadline.is_some_and(|limit| Instant::now() >= limit) {
        return Err(SyncError::DeadlineExceeded {
            program: program.to_owned(),
            stop_note: String::new(),
        });
    }
    let mut command = Command::new(program);
    command
        .args(args)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    // A bounded command gets its own process group, so a timeout can stop the
    // descendants it started rather than only the direct child.
    #[cfg(unix)]
    if deadline.is_some() {
        use std::os::unix::process::CommandExt as _;
        command.process_group(0);
    }
    let mut child = command.spawn().map_err(|err| spawn_error(program, &err))?;
    let group = deadline.map(|_| child.id());

    let stdout_handle = child
        .stdout
        .take()
        .map(|stdout| forward_stream(stdout, false, program));
    let stderr_handle = child
        .stderr
        .take()
        .map(|stderr| forward_stream(stderr, true, program));

    let status = match deadline {
        Some(limit) => wait_bounded(&mut child, limit, program, group)?,
        None => child.wait().map_err(|err| spawn_error(program, &err))?,
    };

    let stdout = join_forwarder(
        stdout_handle,
        &ForwarderWait {
            program,
            stream_name: "stdout",
            deadline,
        },
    )?;
    let stderr = join_forwarder(
        stderr_handle,
        &ForwarderWait {
            program,
            stream_name: "stderr",
            deadline,
        },
    )?;

    Ok(CommandOutput {
        code: status.code(),
        stdout,
        stderr,
    })
}

/// Waits for `child`, killing it once `deadline` passes.
///
/// A completed child is accepted only when the completion is observed before
/// the deadline. An exit observed at or after the deadline is rejected: the
/// budget applies to observing the result as well as to waiting for it, so a
/// caller cannot report success from an attempt that outlived its allowance.
fn wait_bounded(
    child: &mut Child,
    deadline: Instant,
    program: &str,
    group: Option<u32>,
) -> Result<ExitStatus, SyncError> {
    loop {
        if let Some(status) = child.try_wait().map_err(|err| spawn_error(program, &err))? {
            if completed_in_time(Instant::now(), deadline) {
                return Ok(status);
            }
            // The child has been reaped, so its group ID may have been
            // reused; do not signal it.
            return Err(SyncError::DeadlineExceeded {
                program: program.to_owned(),
                stop_note: String::new(),
            });
        }
        let now = Instant::now();
        if now >= deadline {
            let stop_note = kill_tree(child, group);
            return Err(SyncError::DeadlineExceeded {
                program: program.to_owned(),
                stop_note,
            });
        }
        thread::sleep((deadline - now).min(DEADLINE_POLL_INTERVAL));
    }
}

/// Returns whether a completion observed at `now` is still inside `deadline`.
///
/// Split out so the boundary is specified by a named unit test rather than
/// left implicit in the polling loop.
pub(super) fn completed_in_time(now: Instant, deadline: Instant) -> bool { now < deadline }

/// Stops a bounded child and every descendant that stayed in its group.
///
/// The caller must invoke this only while `child` is unreaped. A zombie leader
/// keeps its process-group ID from being reused, so signalling the group here
/// cannot reach an unrelated process. Once the leader has been reaped, its
/// group ID may be reassigned and must not be signalled.
///
/// Returns why the group could not be signalled, if it could not. The direct
/// child is killed either way, so the attempt still returns at its deadline.
fn kill_tree(child: &mut Child, group: Option<u32>) -> String {
    let stop_note = kill_group(group);
    child.kill().ok();
    child.wait().ok();
    stop_note
}

/// Sends `SIGKILL` to the process group `group`, when one was created.
///
/// The signal executable is addressed absolutely so a caller with a restricted
/// `PATH` still stops the group. A direct `libc::kill` is unavailable because
/// this crate forbids unsafe code. The returned note is empty on success and
/// names the failure when the executable could not be run.
#[cfg(unix)]
fn kill_group(group: Option<u32>) -> String {
    let Some(pgid) = group else {
        return String::new();
    };
    // `kill -KILL -<pgid>` stops the whole group, including pipe holders.
    let result = Command::new("/bin/kill")
        .arg("-KILL")
        .arg(format!("-{pgid}"))
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();

    match result {
        Ok(_) => String::new(),
        Err(err) => format!(" (could not stop the process group: {err})"),
    }
}

/// Non-Unix builds cannot create a process group here, so no group is killed.
#[cfg(not(unix))]
fn kill_group(_group: Option<u32>) -> String { String::new() }

/// Builds the error a failed spawn or wait reports.
fn spawn_error(program: &str, err: &std::io::Error) -> SyncError {
    SyncError::Spawn {
        program: program.to_owned(),
        message: err.to_string(),
    }
}
