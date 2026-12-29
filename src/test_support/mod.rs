//! Test support utilities shared across unit and integration tests.

use std::{ffi::OsString, time::Instant};

/// Scripted command runner that returns pre-seeded responses in FIFO order.
///
/// A response is either a captured output or an error, and an error can be
/// queued in place so a test can arm it for a specific call rather than for the
/// next call made.
#[derive(Clone, Debug, Default)]
pub struct ScriptedRunner {
    /// Queued responses, handed out oldest first.
    responses: std::rc::Rc<
        std::cell::RefCell<
            std::collections::VecDeque<Result<ScriptedResponse, crate::sync::SyncError>>,
        >,
    >,
    /// Every call made through the runner, in order.
    invocations: std::rc::Rc<std::cell::RefCell<Vec<CommandInvocation>>>,
    /// Error to return from the next call to the named program, if any.
    next_error: std::rc::Rc<std::cell::RefCell<Option<ScopedError>>>,
    /// Deadlines supplied to `run_until`, in call order.
    deadlines: std::rc::Rc<std::cell::RefCell<Vec<Instant>>>,
}

/// One scripted command outcome.
#[derive(Clone, Debug)]
struct ScriptedResponse {
    /// Output the runner returns.
    output: crate::sync::CommandOutput,
    /// Whether the output bypasses the workload completion protocol.
    ///
    /// A raw response models an SSH-level result such as OpenSSH exiting 255;
    /// a non-raw response models the workload's own status and is wrapped the
    /// way the remote shell wrapper would report it.
    raw: bool,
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
        self.push_scripted(
            crate::sync::CommandOutput {
                code,
                stdout: stdout.into(),
                stderr: stderr.into(),
            },
            false,
        );
    }

    /// Pushes an explicit command output that bypasses the workload
    /// completion protocol.
    ///
    /// Use this to model an SSH transport result, such as OpenSSH exiting 255
    /// or terminating without a status, for a call whose command is wrapped by
    /// the completion protocol. Ordinary [`ScriptedRunner::push_output`] calls
    /// model the workload's own result and are wrapped as the remote shell
    /// would report them.
    ///
    /// # Parameters
    ///
    /// - `code`: process exit status, or `None` when SSH terminated without one.
    /// - `stdout`: captured standard output.
    /// - `stderr`: captured standard error.
    ///
    /// # Returns
    ///
    /// `()` after the raw response is queued at the back of the queue.
    pub fn push_raw_output(
        &self,
        code: Option<i32>,
        stdout: impl Into<String>,
        stderr: impl Into<String>,
    ) {
        self.push_scripted(
            crate::sync::CommandOutput {
                code,
                stdout: stdout.into(),
                stderr: stderr.into(),
            },
            true,
        );
    }

    /// Pushes one response with its raw flag.
    fn push_scripted(&self, output: crate::sync::CommandOutput, raw: bool) {
        self.responses
            .borrow_mut()
            .push_back(Ok(ScriptedResponse { output, raw }));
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
        self.responses.borrow_mut().push_front(Ok(ScriptedResponse {
            output: crate::sync::CommandOutput {
                code: Some(code),
                stdout: String::new(),
                stderr: String::new(),
            },
            raw: true,
        }));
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

        let response = self.next_response(program)?;
        Ok(self.finish_response(args, response))
    }

    /// Pops the next scripted response, reporting a script underrun as a
    /// spawn error naming `program`.
    fn next_response(&self, program: &str) -> Result<ScriptedResponse, crate::sync::SyncError> {
        self.responses.borrow_mut().pop_front().unwrap_or_else(|| {
            Err(crate::sync::SyncError::Spawn {
                program: program.to_owned(),
                message: String::from("no scripted response available"),
            })
        })
    }

    /// Wraps a non-raw workload response in the completion record when the
    /// invocation carries the protocol nonce.
    fn finish_response(
        &self,
        args: &[std::ffi::OsString],
        response: ScriptedResponse,
    ) -> crate::sync::CommandOutput {
        let nonce = args
            .last()
            .and_then(|arg| arg.to_str())
            .and_then(crate::sync::extract_completion_nonce);
        match nonce {
            Some(found_nonce) if !response.raw => {
                wrap_scripted_workload(response.output, &found_nonce)
            }
            _ => response.output,
        }
    }
}

/// Wraps one scripted workload result the way the remote shell wrapper would.
///
/// A workload status is delivered as a completion record on stderr while SSH
/// itself succeeds. An absent status is left unwrapped so the caller observes
/// a missing record, exactly as a transport failure does.
fn wrap_scripted_workload(
    output: crate::sync::CommandOutput,
    nonce: &str,
) -> crate::sync::CommandOutput {
    match output.code {
        Some(status) => crate::sync::CommandOutput {
            code: Some(0),
            stdout: output.stdout,
            stderr: format!(
                "{}{}",
                output.stderr,
                crate::sync::completion_record_line(nonce, status)
            ),
        },
        None => output,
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

mod json;
pub use json::{json_servers, json_volumes};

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
