//! Test support utilities shared across unit and integration tests.
//!
//! The scripted runner, the JSON fixtures and the recorder live together
//! because tests combine them; the runner and fixtures are defined here and
//! the reporter has its own file to keep the module inside its line budget.

use std::{
    ffi::OsString,
    sync::{Arc, Mutex},
};

mod reporting;

pub use reporting::{RecordingReporter, ReportEvent, ReportedAllocation};

/// Scripted command runner that returns pre-seeded outputs in FIFO order.
///
/// Used to drive deterministic command outcomes without spawning processes.
#[derive(Clone, Debug, Default)]
pub struct ScriptedRunner {
    /// Queued outputs, handed out oldest first.
    responses:
        std::rc::Rc<std::cell::RefCell<std::collections::VecDeque<crate::sync::CommandOutput>>>,
    /// Every call made through the runner, in order.
    invocations: std::rc::Rc<std::cell::RefCell<Vec<CommandInvocation>>>,
    /// Error to return from the next call to the named program, if any.
    next_error: std::rc::Rc<std::cell::RefCell<Option<ScopedError>>>,
    /// Optional shared log recording each call by role, for ordering tests.
    event_log: Option<Arc<Mutex<Vec<String>>>>,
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

    /// Pushes a successful exit status.
    pub fn push_success(&self) {
        self.responses
            .borrow_mut()
            .push_back(crate::sync::CommandOutput {
                code: Some(0),
                stdout: String::new(),
                stderr: String::new(),
            });
    }

    /// Pushes a specific exit code.
    pub fn push_exit_code(&self, code: i32) {
        self.responses
            .borrow_mut()
            .push_back(crate::sync::CommandOutput {
                code: Some(code),
                stdout: String::new(),
                stderr: String::new(),
            });
    }

    /// Pushes a failing exit code with stderr text.
    pub fn push_failure(&self, code: i32) {
        self.responses
            .borrow_mut()
            .push_back(crate::sync::CommandOutput {
                code: Some(code),
                stdout: String::new(),
                stderr: String::from("simulated failure"),
            });
    }

    /// Pushes a response with no exit code to simulate abnormal termination.
    pub fn push_missing_exit_code(&self) {
        self.responses
            .borrow_mut()
            .push_back(crate::sync::CommandOutput {
                code: None,
                stdout: String::new(),
                stderr: String::new(),
            });
    }

    /// Pushes an explicit command output response.
    pub fn push_output(
        &self,
        code: Option<i32>,
        stdout: impl Into<String>,
        stderr: impl Into<String>,
    ) {
        self.responses
            .borrow_mut()
            .push_back(crate::sync::CommandOutput {
                code,
                stdout: stdout.into(),
                stderr: stderr.into(),
            });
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
            *last = output;
        } else {
            responses.push_back(output);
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

impl crate::sync::CommandRunner for ScriptedRunner {
    fn run(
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

        let response = self.responses.borrow_mut().pop_front().ok_or_else(|| {
            crate::sync::SyncError::Spawn {
                program: program.to_owned(),
                message: String::from("no scripted response available"),
            }
        })?;
        if let Some(recorded) = self.invocations.borrow_mut().last_mut() {
            recorded.exit_code = response.code;
            recorded.stdout.clone_from(&response.stdout);
        }
        Ok(response)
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
            format!(
                "{{\"id\":\"{id}\",\"zone\":\"{zone}\",\"tags\":[{tags_json}],\"references\":[]}}"
            )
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

/// Produces a volume listing whose one volume is attached to `resource_id`.
///
/// The tuple is `(id, zone, optional tag, resource_id)`.
#[must_use]
fn json_volume_with_reference(volume: (&str, &str, Option<&str>, &str)) -> String {
    let (id, zone, tag, resource_id) = volume;
    let tags = tag.map_or_else(String::new, |value| format!("\"{value}\""));
    format!(
        concat!(
            "{{\"volumes\":[{{\"id\":\"{id}\",\"zone\":\"{zone}\",",
            "\"tags\":[{tags}],\"references\":[{{\"id\":\"ref-1\",",
            "\"product_resource_type\":\"instance_server\",",
            "\"product_resource_id\":\"{resource_id}\",",
            "\"status\":\"attached\"}}]}}],\"total_count\":1}}"
        ),
        id = id,
        zone = zone,
        tags = tags,
        resource_id = resource_id,
    )
}

/// Produces a volume listing whose one tagged volume is attached to
/// `resource_id`.
#[must_use]
pub fn json_volume_attached(id: &str, zone: &str, tag: &str, resource_id: &str) -> String {
    json_volume_with_reference((id, zone, Some(tag), resource_id))
}

/// Produces a listing whose one untagged volume is attached to `resource_id`.
///
/// The tuple is `(id, zone, resource_id)`.
#[must_use]
pub fn json_volume_attached_untagged(volume: (&str, &str, &str)) -> String {
    let (id, zone, resource_id) = volume;
    json_volume_with_reference((id, zone, None, resource_id))
}

/// Produces a listing whose one untagged volume has a reference with no ID.
///
/// The tuple is `(id, zone)`.
#[must_use]
pub fn json_volume_reference_without_id(volume: (&str, &str)) -> String {
    let (id, zone) = volume;
    format!(
        concat!(
            "{{\"volumes\":[{{\"id\":\"{id}\",\"zone\":\"{zone}\",",
            "\"tags\":[],\"references\":[{{\"id\":\"ref-1\",",
            "\"product_resource_type\":\"instance_server\",",
            "\"status\":\"attached\"}}]}}],\"total_count\":1}}"
        ),
        id = id,
        zone = zone,
    )
}

/// Produces a volume listing that omits the attachment state.
#[must_use]
pub fn json_volume_without_references(id: &str, zone: &str, tag: &str) -> String {
    format!(
        concat!(
            "{{\"volumes\":[{{\"id\":\"{id}\",\"zone\":\"{zone}\",",
            "\"tags\":[\"{tag}\"]}}],\"total_count\":1}}"
        ),
        id = id,
        zone = zone,
        tag = tag,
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
