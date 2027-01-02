//! Test support utilities shared across unit and integration tests.

use std::{ffi::OsString, time::Instant};

use crate::sync::CommandOutput;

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

    /// Returns a snapshot of all invocations recorded so far.
    #[must_use]
    pub fn invocations(&self) -> Vec<CommandInvocation> { self.invocations.borrow().clone() }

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
        self.enqueue(CommandOutput {
            code,
            stdout: stdout.into(),
            stderr: stderr.into(),
            ..CommandOutput::default()
        });
    }

    /// Queues `output` at the back of the response queue.
    fn enqueue(&self, output: CommandOutput) { self.responses.borrow_mut().push_back(Ok(output)); }

    /// Queues `output` ahead of every response already queued.
    fn enqueue_front(&self, output: CommandOutput) {
        self.responses.borrow_mut().push_front(Ok(output));
    }

    /// Pushes an error response at the back of the queue.
    ///
    /// Unlike [`ScriptedRunner::fail_next_for`], this error is returned in its
    /// queued position, so a test can arrange a failure for a call that is
    /// several invocations away.
    pub fn push_error(&self, error: crate::sync::SyncError) {
        self.responses.borrow_mut().push_back(Err(error));
    }

    /// Pushes a successful response whose standard output is marked truncated.
    ///
    /// Consumers that require complete output, such as JSON parsers, use this
    /// to observe how they reject a capture that hit the streaming limit.
    ///
    /// # Parameters
    /// - `stdout`: retained tail of the stream, not the discarded prefix.
    ///
    /// # Returns
    /// `()` after the response is queued.
    pub fn push_truncated_stdout(&self, stdout: impl Into<String>) {
        self.enqueue(CommandOutput {
            code: Some(0),
            stdout: stdout.into(),
            stdout_truncated: true,
            ..CommandOutput::default()
        });
    }

    /// Pushes a successful response whose standard error is marked truncated.
    ///
    /// # Parameters
    /// - `stderr`: retained tail of the stream, not the discarded prefix.
    ///
    /// # Returns
    /// `()` after the response is queued.
    pub fn push_truncated_stderr(&self, stderr: impl Into<String>) {
        self.enqueue(CommandOutput {
            code: Some(0),
            stderr: stderr.into(),
            stderr_truncated: true,
            ..CommandOutput::default()
        });
    }

    /// Pushes a specific exit code ahead of every response already queued.
    pub fn push_front_exit_code(&self, code: i32) {
        self.enqueue_front(CommandOutput {
            code: Some(code),
            ..CommandOutput::default()
        });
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
        self.invocations.borrow_mut().push(CommandInvocation {
            program: program.to_owned(),
            args: args.to_vec(),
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

        self.responses.borrow_mut().pop_front().unwrap_or_else(|| {
            Err(crate::sync::SyncError::Spawn {
                program: program.to_owned(),
                message: String::from("no scripted response available"),
            })
        })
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

    fn run_captured(
        &self,
        program: &str,
        args: &[std::ffi::OsString],
    ) -> Result<crate::sync::CommandOutput, crate::sync::SyncError> {
        self.respond(program, args)
    }

    fn run_captured_until(
        &self,
        program: &str,
        args: &[std::ffi::OsString],
        deadline: Instant,
    ) -> Result<crate::sync::CommandOutput, crate::sync::SyncError> {
        self.deadlines.borrow_mut().push(deadline);
        self.respond(program, args)
    }
}

/// Renders `(id, zone, tags)` triples as comma-separated JSON objects.
///
/// Values are inserted without JSON escaping, so they must not contain
/// quotes, backslashes, or any JSON control character. A newline is the easy
/// one to miss: it needs no quote or backslash, yet inserting it unescaped
/// yields invalid JSON rather than the ID the script meant.
fn json_tagged_resources(items: &[(&str, &str, &[&str])]) -> String {
    items
        .iter()
        .map(|(id, zone, tags)| {
            let tags_json = tags
                .iter()
                .map(|tag| format!("\"{tag}\""))
                .collect::<Vec<_>>()
                .join(",");
            format!("{{\"id\":\"{id}\",\"zone\":\"{zone}\",\"tags\":[{tags_json}]}}")
        })
        .collect::<Vec<_>>()
        .join(",")
}

/// Produces a minimal JSON payload matching `scw instance server list -o json`.
#[must_use]
pub fn json_servers(servers: &[(&str, &str, &[&str])]) -> String {
    let items = json_tagged_resources(servers);
    format!(
        "{{\"servers\":[{items}],\"total_count\":{}}}",
        servers.len()
    )
}

/// Produces a minimal JSON payload matching `scw block volume list -o json`.
#[must_use]
pub fn json_volumes(volumes: &[(&str, &str, &[&str])]) -> String {
    let items = json_tagged_resources(volumes);
    format!(
        "{{\"volumes\":[{items}],\"total_count\":{}}}",
        volumes.len()
    )
}

/// Reporter that records every fact it is given, in call order.
///
/// Used by the orchestration tests to assert what a run or init reports
/// without capturing a process stream. One ordered history is kept so a test
/// can prove the plan is reported before the allocation; separate per-kind
/// vectors would let the wrong order pass.
#[derive(Clone, Debug, Default)]
pub struct RecordingReporter {
    /// Every callback received so far, in call order.
    events: std::sync::Arc<std::sync::Mutex<Vec<ReportEvent>>>,
}

/// One reporter callback, in the order it happened.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ReportEvent {
    /// A resolved boot plan was reported.
    Plan(crate::boot_volume::BootVolumePlan),
    /// A created instance was reported.
    Allocation(ReportedAllocation),
}

/// One `instance_created` report, reduced to what the assertions read.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ReportedAllocation {
    /// The boot record the handle carried, or `None` when it had none.
    pub boot_volume: Option<String>,
    /// The cache volume identifier the request named.
    pub cache_volume_id: Option<String>,
}

impl RecordingReporter {
    /// Creates a reporter with nothing recorded.
    #[must_use]
    pub fn new() -> Self { Self::default() }

    /// Returns every event recorded so far, in call order.
    #[must_use]
    pub fn events(&self) -> Vec<ReportEvent> {
        self.events
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    /// Returns the plans recorded so far, in call order.
    #[must_use]
    pub fn plans(&self) -> Vec<crate::boot_volume::BootVolumePlan> {
        self.events()
            .into_iter()
            .filter_map(|event| match event {
                ReportEvent::Plan(plan) => Some(plan),
                ReportEvent::Allocation(_) => None,
            })
            .collect()
    }

    /// Returns the allocations recorded so far, in call order.
    #[must_use]
    pub fn allocations(&self) -> Vec<ReportedAllocation> {
        self.events()
            .into_iter()
            .filter_map(|event| match event {
                ReportEvent::Plan(_) => None,
                ReportEvent::Allocation(allocation) => Some(allocation),
            })
            .collect()
    }
}

impl crate::provisioning::ProvisioningReporter for RecordingReporter {
    fn plan_resolved(&self, plan: &crate::boot_volume::BootVolumePlan) {
        self.events
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(ReportEvent::Plan(*plan));
    }

    fn instance_created(
        &self,
        handle: &crate::backend::InstanceHandle,
        cache_volume_id: Option<&str>,
    ) {
        self.events
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(ReportEvent::Allocation(ReportedAllocation {
                boot_volume: handle
                    .boot_volume
                    .as_ref()
                    .map(|allocation| allocation.root.id.clone()),
                cache_volume_id: cache_volume_id.map(str::to_owned),
            }));
    }
}
