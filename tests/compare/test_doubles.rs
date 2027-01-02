//! Doubles for the paired-comparison behaviour suite.
//!
//! The backend double lives in [`super::backend_double`]. The runner records
//! every command so the schedule's order can be asserted from evidence rather
//! than from the printed headers. Guest `realpath` and arm-target replies are
//! scripted here so destination validation and preparation failures can be
//! driven deterministically.

use std::{cell::RefCell, collections::VecDeque, ffi::OsString, rc::Rc};

use mriya::{
    sync::{CommandOutput, CommandRunner, SyncError, WrapperOutcome},
    test_support::CommandInvocation,
};

use super::{
    guest_markers::Marker,
    scripted_replies::{
        ArmTargetsReply,
        RealpathReply,
        default_realpath_reply,
        scripted_arm_targets_reply,
        scripted_realpath_reply,
    },
};

/// Runner that succeeds unless a workload invocation is scripted to fail.
#[derive(Clone, Debug, Default)]
pub struct RecordingRunner {
    /// Every invocation, in order.
    invocations: Rc<RefCell<Vec<CommandInvocation>>>,
    /// Scripted replies for guest `realpath` calls, oldest first.
    realpath_replies: Rc<RefCell<VecDeque<RealpathReply>>>,
    /// A scripted failure for the per-arm target preparation call.
    arm_targets_reply: Rc<RefCell<Option<ArmTargetsReply>>>,
    /// A scripted failure at one workload invocation.
    fail_workload_at: Rc<RefCell<Option<(usize, i32)>>>,
    /// How many workload invocations have been seen.
    workload_count: Rc<RefCell<usize>>,
    /// Payload fragment that identifies the workload invocation.
    workload_marker: Rc<RefCell<Option<String>>>,
    /// Cancellation handle to fire when a directory-creation command runs.
    cancel_on_directory: Rc<RefCell<Option<mriya::CancelHandle>>>,
    /// Whether the next rsync transfer should fail.
    fail_sync: Rc<RefCell<bool>>,
    /// Cancel after this many workload invocations, when set.
    cancel_after_workload: Rc<RefCell<Option<(usize, mriya::CancelHandle)>>>,
    /// Scripted wrapper outcome at one workload invocation.
    wrapper_outcome_at: Rc<RefCell<Option<(usize, WrapperOutcome)>>>,
    /// Whether the bounded runner methods honour deadlines.
    supports_deadlines: Rc<RefCell<bool>>,
}

impl RecordingRunner {
    /// Creates a runner with no scripted failures.
    pub fn new() -> Self {
        let runner = Self::default();
        *runner.supports_deadlines.borrow_mut() = true;
        runner
    }

    /// Makes the runner's bounded methods ignore their deadlines.
    pub fn ignore_deadlines(&self) { *self.supports_deadlines.borrow_mut() = false; }

    /// Marks SSH payloads containing `marker` as workload invocations.
    pub fn mark_workload(&self, marker: &str) {
        *self.workload_marker.borrow_mut() = Some(marker.to_owned());
    }

    /// Makes the `at`-th workload invocation (counting from one) exit `code`.
    pub fn fail_workload_at(&self, at: usize, code: i32) {
        *self.fail_workload_at.borrow_mut() = Some((at, code));
    }

    /// Cancels `cancellation` when a directory-creation command runs.
    pub fn cancel_on_directory(&self, handle: mriya::CancelHandle) {
        *self.cancel_on_directory.borrow_mut() = Some(handle);
    }

    /// Makes the next rsync transfer fail.
    pub fn fail_sync(&self) { *self.fail_sync.borrow_mut() = true; }

    /// Cancels `cancellation` after the `at`-th workload invocation.
    pub fn cancel_after_workload(&self, at: usize, handle: mriya::CancelHandle) {
        *self.cancel_after_workload.borrow_mut() = Some((at, handle));
    }

    /// Makes the `at`-th workload invocation report `outcome` through its
    /// wrapper markers, refusing the start while an outcome is already armed.
    pub fn wrapper_outcome_at(&self, at: usize, outcome: WrapperOutcome) {
        assert!(
            self.wrapper_outcome_at.borrow().is_none(),
            "a wrapper outcome is already scripted"
        );
        *self.wrapper_outcome_at.borrow_mut() = Some((at, outcome));
    }

    /// Queues a `realpath` output for the next guest path-resolution call.
    pub fn push_realpath_output(&self, code: Option<i32>, stdout: &str, stderr: &str) {
        self.realpath_replies
            .borrow_mut()
            .push_back(RealpathReply::Output(CommandOutput {
                code,
                stdout: stdout.to_owned(),
                stderr: stderr.to_owned(),
            }));
    }

    /// Queues a guest wrapper deadline stop for the next `realpath` call.
    pub fn push_realpath_deadline(&self) {
        self.realpath_replies
            .borrow_mut()
            .push_back(RealpathReply::DeadlineStop);
    }

    /// Makes the arm-target preparation call fail to start SSH.
    pub fn fail_arm_targets_spawn(&self) {
        *self.arm_targets_reply.borrow_mut() = Some(ArmTargetsReply::Spawn);
    }

    /// Makes the arm-target preparation call exit with `code`.
    pub fn fail_arm_targets_exit(&self, code: i32) {
        *self.arm_targets_reply.borrow_mut() = Some(ArmTargetsReply::Exit(code));
    }

    /// Makes the arm-target preparation wrapper fail.
    pub fn fail_arm_targets_wrapper(&self) {
        *self.arm_targets_reply.borrow_mut() = Some(ArmTargetsReply::WrapperFailed);
    }

    /// Makes the arm-target preparation wrapper stop at the deadline.
    pub fn expire_arm_targets_wrapper(&self) {
        *self.arm_targets_reply.borrow_mut() = Some(ArmTargetsReply::DeadlineExceeded);
    }

    /// Returns every invocation recorded so far.
    pub fn invocations(&self) -> Vec<CommandInvocation> { self.invocations.borrow().clone() }

    /// Returns how many workload invocations ran.
    pub fn workload_count(&self) -> usize { *self.workload_count.borrow() }

    /// Reports whether `args` identify a workload invocation.
    fn is_workload(&self, program: &str, args: &[OsString]) -> bool {
        if program != "ssh" {
            return false;
        }
        let Some(marker) = self.workload_marker.borrow().clone() else {
            return false;
        };
        args.last()
            .is_some_and(|arg| arg.to_string_lossy().contains(&marker))
    }
}

impl CommandRunner for RecordingRunner {
    fn run(&self, program: &str, args: &[OsString]) -> Result<CommandOutput, SyncError> {
        self.invocations.borrow_mut().push(CommandInvocation {
            program: program.to_owned(),
            args: args.to_vec(),
        });

        self.maybe_cancel_on_directory(args);
        if let Some(reply) = scripted_realpath_reply(&self.realpath_replies, program, args) {
            return match reply {
                RealpathReply::Output(output) => Ok(output),
                RealpathReply::DeadlineStop => {
                    let payload = args
                        .last()
                        .map_or_else(String::new, |arg| arg.to_string_lossy().into_owned());
                    Ok(CommandOutput {
                        code: Some(251),
                        stdout: String::new(),
                        stderr: Marker::Lifetime.extract(&payload),
                    })
                }
            };
        }
        if let Some(reply) = default_realpath_reply(program, args) {
            return Ok(reply);
        }
        if let Some(reply) = scripted_arm_targets_reply(&self.arm_targets_reply, program, args) {
            return reply;
        }
        if let Some(output) = self.scripted_transfer_failure(program) {
            return Ok(output);
        }
        if let Some(output) = self.scripted_workload_failure(program, args) {
            return Ok(output);
        }

        Ok(CommandOutput {
            code: Some(0),
            stdout: String::new(),
            stderr: String::new(),
        })
    }

    fn supports_deadlines(&self) -> bool { *self.supports_deadlines.borrow() }
}

impl RecordingRunner {
    /// Cancels the scenario when a directory-creation command runs.
    fn maybe_cancel_on_directory(&self, args: &[OsString]) {
        let creates_directory = args
            .iter()
            .any(|arg| arg.to_string_lossy().contains("mkdir -p"));
        if !creates_directory {
            return;
        }
        if let Some(handle) = self.cancel_on_directory.borrow().as_ref() {
            handle.cancel(mriya::Signal::Interrupt);
        }
    }

    /// Returns the scripted transfer failure, when one applies.
    fn scripted_transfer_failure(&self, program: &str) -> Option<CommandOutput> {
        (program == "rsync" && *self.fail_sync.borrow()).then(|| CommandOutput {
            code: Some(1),
            stdout: String::new(),
            stderr: String::from("transfer failed"),
        })
    }

    /// Records one workload invocation and returns its scripted outcome.
    fn scripted_workload_failure(&self, program: &str, args: &[OsString]) -> Option<CommandOutput> {
        if !self.is_workload(program, args) {
            return None;
        }
        let mut count = self.workload_count.borrow_mut();
        *count += 1;
        let position = *count;
        drop(count);

        if let Some((at, handle)) = self.cancel_after_workload.borrow().clone()
            && position == at
        {
            handle.cancel(mriya::Signal::Interrupt);
        }

        if let Some(output) = self.scripted_wrapper_outcome(position, args) {
            return Some(output);
        }

        let scripted = *self.fail_workload_at.borrow();
        let (at, code) = scripted?;
        (position == at).then(|| CommandOutput {
            code: Some(code),
            stdout: String::new(),
            stderr: String::new(),
        })
    }

    /// Returns the wrapper scripted for `position`, when one applies.
    fn scripted_wrapper_outcome(
        &self,
        position: usize,
        args: &[OsString],
    ) -> Option<CommandOutput> {
        let (at, outcome) = (*self.wrapper_outcome_at.borrow())?;
        if position != at {
            return None;
        }
        let payload = args.last()?.to_string_lossy().into_owned();
        let (code, marker) = match outcome {
            WrapperOutcome::DeadlineExceeded => (Some(251), Marker::Lifetime.extract(&payload)),
            WrapperOutcome::WrapperFailed => (Some(252), Marker::Wrapper.extract(&payload)),
            WrapperOutcome::WorkloadFinished => return None,
        };
        Some(CommandOutput {
            code,
            stdout: String::new(),
            stderr: marker,
        })
    }
}
