//! Test support utilities shared across unit and integration tests.
//!
//! The scripted runner, the JSON fixtures and the recorder live together
//! because tests combine them; the runner and fixtures are defined here and
//! the reporter has its own file to keep the module inside its line budget.

use std::{
    ffi::OsString,
    sync::{Arc, Mutex},
    time::Instant,
};

mod json;
mod reporting;

pub use json::{
    json_servers,
    json_volume_attached,
    json_volume_attached_untagged,
    json_volume_reference_without_id,
    json_volume_without_references,
    json_volumes,
};
pub use reporting::{RecordingReporter, ReportEvent, ReportedAllocation};

/// Scripted command runner that returns pre-seeded responses in FIFO order.
///
/// Used to drive deterministic command outcomes without spawning processes.
/// A response is either a captured output or an error, and an error can be
/// queued in place so a test can arm it for a specific call rather than for the
/// next call made.
#[derive(Clone, Debug, Default)]
pub struct ScriptedRunner {
    /// Queued responses, handed out oldest first.
    responses: std::rc::Rc<
        std::cell::RefCell<
            std::collections::VecDeque<Result<crate::sync::CommandOutput, crate::sync::SyncError>>,
        >,
    >,
    /// Every call made through the runner, in order.
    invocations: std::rc::Rc<std::cell::RefCell<Vec<CommandInvocation>>>,
    /// Error to return from the next call to the named program, if any.
    next_error: std::rc::Rc<std::cell::RefCell<Option<ScopedError>>>,
    /// Optional shared log recording each call by role, for ordering tests.
    event_log: Option<Arc<Mutex<Vec<String>>>>,
    /// Deadlines supplied to `run_until`, in call order.
    deadlines: std::rc::Rc<std::cell::RefCell<Vec<Instant>>>,
}

/// An error armed for a specific program.
#[derive(Clone, Debug)]
struct ScopedError {
    /// Program whose call should fail.
    program: String,
    /// Error returned for that call.
    error: crate::sync::SyncError,
}

/// Records a single invocation made through [`ScriptedRunner`].
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CommandInvocation {
    /// Program name as passed to the runner.
    pub program: String,
    /// Arguments passed to the program.
    pub args: Vec<OsString>,
    /// Exit code the scripted runner returned, or `None` when the fake
    /// produced no status.
    pub exit_code: Option<i32>,
    /// Standard output the scripted runner returned.
    pub stdout: String,
}

impl CommandInvocation {
    /// Returns a shell-like command string for assertions.
    #[must_use]
    pub fn command_string(&self) -> String {
        let mut parts = Vec::with_capacity(self.args.len() + 1);
        parts.push(self.program.clone());
        parts.extend(
            self.args
                .iter()
                .map(|arg| arg.to_string_lossy().into_owned()),
        );
        parts.join(" ")
    }
}

impl ScriptedRunner {
    /// Creates a new runner with no queued responses.
    #[must_use]
    pub fn new() -> Self { Self::default() }

    /// Creates a runner that also appends each call to a shared event log.
    ///
    /// The log records the call's role, such as `rsync` or `unmount`, so a
    /// scenario can assert ordering against a backend event log.
    #[must_use]
    pub fn with_event_log(event_log: Arc<Mutex<Vec<String>>>) -> Self {
        Self {
            event_log: Some(event_log),
            ..Self::default()
        }
    }

    /// Records one call in the shared event log when one is attached.
    fn record_event(&self, program: &str, args: &[std::ffi::OsString]) {
        let Some(log) = &self.event_log else {
            return;
        };
        let role = args
            .last()
            .map(|arg| arg.to_string_lossy().into_owned())
            .map_or_else(
                || program.to_owned(),
                |payload| {
                    if payload.contains("umount") {
                        String::from("unmount")
                    } else if payload.contains("mount -o defaults") {
                        String::from("mount")
                    } else {
                        program.to_owned()
                    }
                },
            );
        if let Ok(mut events) = log.lock() {
            events.push(role);
        }
    }

    /// Returns a snapshot of all invocations recorded so far.
    #[must_use]
    pub fn invocations(&self) -> Vec<CommandInvocation> { self.invocations.borrow().clone() }

    /// Keeps only the first `count` queued responses.
    ///
    /// A scenario that scripts a later failure can call this to discard
    /// responses queued for steps that the failure prevents, making the
    /// scenario independent of the order in which its Givens run.
    pub fn truncate_responses(&self, count: usize) { self.responses.borrow_mut().truncate(count); }

    /// Returns the deadlines supplied to `run_until`, in call order.
    ///
    /// The runner does not enforce these deadlines; it records them so a test
    /// can assert the bound a caller supplied.
    #[must_use]
    pub fn deadlines(&self) -> Vec<Instant> { self.deadlines.borrow().clone() }

    /// Pushes a successful exit status.
    pub fn push_success(&self) { self.push_output(Some(0), "", ""); }

    /// Pushes a specific exit code.
    pub fn push_exit_code(&self, code: i32) { self.push_output(Some(code), "", ""); }

    /// Pushes a failing exit code with stderr text.
    pub fn push_failure(&self, code: i32) { self.push_output(Some(code), "", "simulated failure"); }

    /// Pushes a response with no exit code to simulate abnormal termination.
    pub fn push_missing_exit_code(&self) { self.push_output(None, "", ""); }

    /// Pushes an explicit command output response.
    pub fn push_output(
        &self,
        code: Option<i32>,
        stdout: impl Into<String>,
        stderr: impl Into<String>,
    ) {
        self.responses
            .borrow_mut()
            .push_back(Ok(crate::sync::CommandOutput {
                code,
                stdout: stdout.into(),
                stderr: stderr.into(),
            }));
    }

    /// Pushes an error response at the back of the queue.
    ///
    /// Unlike [`ScriptedRunner::fail_next_for`], this error is returned in its
    /// queued position, so a test can arrange a failure for a call that is
    /// several invocations away.
    pub fn push_error(&self, error: crate::sync::SyncError) {
        self.responses.borrow_mut().push_back(Err(error));
    }

    /// Pushes a specific exit code ahead of every response already queued.
    pub fn push_front_exit_code(&self, code: i32) {
        self.responses
            .borrow_mut()
            .push_front(Ok(crate::sync::CommandOutput {
                code: Some(code),
                stdout: String::new(),
                stderr: String::new(),
            }));
    }

    /// Replaces the most recently queued output.
    ///
    /// A scenario whose call order is fixed by the production workflow can
    /// change one outcome without rebuilding the whole queue. For example, the
    /// unmount that follows the remote command keeps its position and only its
    /// exit status changes.
    pub fn replace_last_output(
        &self,
        code: Option<i32>,
        stdout: impl Into<String>,
        stderr: impl Into<String>,
    ) {
        let output = crate::sync::CommandOutput {
            code,
            stdout: stdout.into(),
            stderr: stderr.into(),
        };
        let mut responses = self.responses.borrow_mut();
        if let Some(last) = responses.back_mut() {
            *last = Ok(output);
        } else {
            responses.push_back(Ok(output));
        }
    }

    /// Forces the next invocation of `program` to return the provided error.
    pub fn fail_next_for(&self, program: &str, error: crate::sync::SyncError) {
        *self.next_error.borrow_mut() = Some(ScopedError {
            program: program.to_owned(),
            error,
        });
    }

    /// Forces the next invocation to return a spawn error with the provided message.
    pub fn fail_next_spawn(&self, program: &str, message: &str) {
        self.fail_next_for(
            program,
            crate::sync::SyncError::Spawn {
                program: program.to_owned(),
                message: message.to_owned(),
            },
        );
    }
}

impl ScriptedRunner {
    /// Records one call and returns the response it should receive.
    fn respond(
        &self,
        program: &str,
        args: &[std::ffi::OsString],
    ) -> Result<crate::sync::CommandOutput, crate::sync::SyncError> {
        self.record_event(program, args);
        // Record the attempt before any early return, so a failure path still
        // shows which command was tried.
        self.invocations.borrow_mut().push(CommandInvocation {
            program: program.to_owned(),
            args: args.to_vec(),
            exit_code: None,
            stdout: String::new(),
        });

        let error_to_return = {
            let mut pending = self.next_error.borrow_mut();
            match pending.as_ref() {
                Some(scoped) if scoped.program == program => {
                    pending.take().map(|taken| taken.error)
                }
                _ => None,
            }
        };

        if let Some(error) = error_to_return {
            return Err(error);
        }

        let response = self.responses.borrow_mut().pop_front().unwrap_or_else(|| {
            Err(crate::sync::SyncError::Spawn {
                program: program.to_owned(),
                message: String::from("no scripted response available"),
            })
        })?;
        if let Some(recorded) = self.invocations.borrow_mut().last_mut() {
            recorded.exit_code = response.code;
            recorded.stdout.clone_from(&response.stdout);
        }
        Ok(response)
    }
}

impl crate::sync::CommandRunner for ScriptedRunner {
    fn run(
        &self,
        program: &str,
        args: &[std::ffi::OsString],
    ) -> Result<crate::sync::CommandOutput, crate::sync::SyncError> {
        self.respond(program, args)
    }

    fn run_until(
        &self,
        program: &str,
        args: &[std::ffi::OsString],
        deadline: Instant,
    ) -> Result<crate::sync::CommandOutput, crate::sync::SyncError> {
        self.deadlines.borrow_mut().push(deadline);
        self.respond(program, args)
    }
}
