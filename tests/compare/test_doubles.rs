//! Doubles for the paired-comparison behaviour suite.
//!
//! The backend double lives in [`super::backend_double`]. The runner records
//! every command so the schedule's order can be asserted from evidence rather
//! than from the printed headers.

use std::{cell::RefCell, collections::VecDeque, ffi::OsString, rc::Rc};

use mriya::{
    sync::{CommandOutput, CommandRunner, SyncError, WrapperOutcome},
    test_support::CommandInvocation,
};

/// A scripted reply for a guest `realpath` call.
#[derive(Clone, Debug)]
enum RealpathReply {
    /// Return this command output.
    Output(CommandOutput),
    /// Report that the guest wrapper stopped `realpath` at the deadline.
    DeadlineStop,
}

/// Runner that succeeds unless a workload invocation is scripted to fail.
#[derive(Clone, Debug, Default)]
pub struct RecordingRunner {
    /// Every invocation, in order.
    invocations: Rc<RefCell<Vec<CommandInvocation>>>,
    /// Scripted replies for guest `realpath` calls, oldest first.
    realpath_replies: Rc<RefCell<VecDeque<RealpathReply>>>,
    /// A scripted failure at one workload invocation.
    fail_workload_at: Rc<RefCell<Option<(usize, i32)>>>,
    /// How many workload invocations have been seen.
    workload_count: Rc<RefCell<usize>>,
    /// Payload fragment that identifies the workload invocation.
    workload_marker: Rc<RefCell<Option<String>>>,
    /// Cancellation flag to set when a directory-creation command runs.
    cancel_on_directory: Rc<RefCell<Option<mriya::Cancellation>>>,
    /// Whether the next rsync transfer should fail.
    fail_sync: Rc<RefCell<bool>>,
    /// Cancel after this many workload invocations, when set.
    cancel_after_workload: Rc<RefCell<Option<(usize, mriya::Cancellation)>>>,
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
    pub fn cancel_on_directory(&self, cancellation: mriya::Cancellation) {
        *self.cancel_on_directory.borrow_mut() = Some(cancellation);
    }

    /// Makes the next rsync transfer fail.
    pub fn fail_sync(&self) { *self.fail_sync.borrow_mut() = true; }

    /// Cancels `cancellation` after the `at`-th workload invocation.
    pub fn cancel_after_workload(&self, at: usize, cancellation: mriya::Cancellation) {
        *self.cancel_after_workload.borrow_mut() = Some((at, cancellation));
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
        if let Some(reply) = self.scripted_realpath_reply(program, args) {
            return match reply {
                RealpathReply::Output(output) => Ok(output),
                RealpathReply::DeadlineStop => {
                    let payload = args
                        .last()
                        .map_or_else(String::new, |arg| arg.to_string_lossy().into_owned());
                    Ok(CommandOutput {
                        code: Some(251),
                        stdout: String::new(),
                        stderr: Self::marker_in_payload(
                            &payload,
                            "mriya: command lifetime exceeded ",
                        ),
                    })
                }
            };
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
    /// Returns the scripted reply for a guest `realpath` call, when one applies.
    fn scripted_realpath_reply(&self, program: &str, args: &[OsString]) -> Option<RealpathReply> {
        if program != "ssh" {
            return None;
        }
        let is_realpath = args
            .last()
            .is_some_and(|arg| arg.to_string_lossy().contains("realpath -m -z --"));
        if !is_realpath {
            return None;
        }
        self.realpath_replies.borrow_mut().pop_front()
    }

    /// Cancels the scenario when a directory-creation command runs.
    fn maybe_cancel_on_directory(&self, args: &[OsString]) {
        let creates_directory = args
            .iter()
            .any(|arg| arg.to_string_lossy().contains("mkdir -p"));
        if !creates_directory {
            return;
        }
        if let Some(flag) = self.cancel_on_directory.borrow().as_ref() {
            flag.cancel();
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

        if let Some((at, flag)) = self.cancel_after_workload.borrow().clone()
            && position == at
        {
            flag.cancel();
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

    /// Returns the marker line embedded in `payload` for `prefix`.
    ///
    /// The wrapper embeds its freshly generated nonce markers in the command
    /// it sends, so the double reads back the same marker the call will
    /// authenticate.
    fn marker_in_payload(payload: &str, prefix: &str) -> String {
        let start = payload.find(prefix).unwrap_or(payload.len()) + prefix.len();
        let tail = payload.get(start.min(payload.len())..).unwrap_or_default();
        let end = tail
            .find(|character: char| {
                character == '\'' || character == '\n' || character.is_whitespace()
            })
            .unwrap_or(tail.len());
        format!("{prefix}{}", tail.get(..end).unwrap_or_default())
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
            WrapperOutcome::DeadlineExceeded => (
                Some(251),
                Self::marker_in_payload(&payload, "mriya: command lifetime exceeded "),
            ),
            WrapperOutcome::WrapperFailed => (
                Some(252),
                Self::marker_in_payload(&payload, "mriya: deadline wrapper failed "),
            ),
            WrapperOutcome::WorkloadFinished => return None,
        };
        Some(CommandOutput {
            code,
            stdout: String::new(),
            stderr: marker,
        })
    }
}
