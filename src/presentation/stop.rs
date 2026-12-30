//! Operator-facing rendering for stop reasons and forced-exit diagnostics.
//!
//! The domain `StopReason` enum identifies why a run stopped without naming
//! signals or transport conventions. This adapter supplies the signal wording
//! operators read in error messages and forced-exit summaries, and renders
//! the diagnostic snapshot captured from `RunControl`.

use std::fmt;

use crate::run_control::{DiagnosticSnapshot, StopReason};

/// Renders a [`StopReason`] as the operator-facing phrase used in diagnostics.
///
/// The domain enum describes why a run stopped without naming signals or
/// transport conventions; this adapter supplies the signal wording operators
/// read in error messages and forced-exit summaries.
///
/// # Parameters
///
/// - `reason`: the stop reason to render.
///
/// # Returns
///
/// `"interrupted by SIGINT"`, `"terminated by SIGTERM"`, or
/// `"run timeout reached"`.
///
/// # Examples
///
/// ```
/// use mriya::{presentation::stop::render_stop_reason, run_control::StopReason};
///
/// assert_eq!(
///     render_stop_reason(StopReason::TimedOut),
///     "run timeout reached",
/// );
/// ```
#[must_use]
pub const fn render_stop_reason(reason: StopReason) -> &'static str {
    match reason {
        StopReason::Interrupted => "interrupted by SIGINT",
        StopReason::Terminated => "terminated by SIGTERM",
        StopReason::TimedOut => "run timeout reached",
    }
}

/// Renders the short label for a [`StopReason`] used in diagnostics.
///
/// # Parameters
///
/// - `reason`: the stop reason to label.
///
/// # Returns
///
/// `"SIGINT"`, `"SIGTERM"`, or `"timeout"`.
///
/// # Examples
///
/// ```
/// use mriya::{presentation::stop::render_stop_label, run_control::StopReason};
///
/// assert_eq!(render_stop_label(StopReason::Interrupted), "SIGINT");
/// ```
#[must_use]
pub const fn render_stop_label(reason: StopReason) -> &'static str {
    match reason {
        StopReason::Interrupted => "SIGINT",
        StopReason::Terminated => "SIGTERM",
        StopReason::TimedOut => "timeout",
    }
}

impl fmt::Display for StopReason {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(render_stop_reason(*self))
    }
}

/// Renders the diagnostic summary printed on a forced exit.
///
/// The summary names the first stop reason, the run tag, project, zone, and
/// every known resource identifier. It never contains credentials.
///
/// # Parameters
///
/// - `snapshot`: diagnostic facts captured from the run control.
///
/// # Returns
///
/// The diagnostic text without credentials.
///
/// # Examples
///
/// ```
/// use mriya::{
///     presentation::stop::render_diagnostic_summary,
///     run_control::{DiagnosticSnapshot, StopReason},
/// };
///
/// let snapshot = DiagnosticSnapshot {
///     run_tag: Some(String::from("mriya-run-1")),
///     project_id: Some(String::from("project")),
///     zone: Some(String::from("fr-par-1")),
///     resources: Vec::new(),
///     stop_reason: Some(StopReason::TimedOut),
/// };
/// assert!(render_diagnostic_summary(&snapshot).contains("run timeout reached"));
/// ```
#[must_use]
pub fn render_diagnostic_summary(snapshot: &DiagnosticSnapshot) -> String {
    let reason = snapshot.stop_reason.map_or_else(
        || String::from("none"),
        |reason| render_stop_reason(reason).to_owned(),
    );
    let resources = if snapshot.resources.is_empty() {
        String::from("none known")
    } else {
        snapshot
            .resources
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join(", ")
    };
    format!(
        "first stop: {reason}; run tag: {}; project: {}; zone: {}; residual resources: {resources}",
        snapshot.run_tag.as_deref().unwrap_or("unset"),
        snapshot.project_id.as_deref().unwrap_or("unset"),
        snapshot.zone.as_deref().unwrap_or("unset"),
    )
}

/// Renders the complete forced-exit diagnostic text.
///
/// # Parameters
///
/// - `first`: first stop reason, which decides the status line.
/// - `snapshot`: diagnostic facts captured from the run control.
///
/// # Returns
///
/// The complete forced-exit diagnostic text.
#[must_use]
pub fn render_forced_exit(first: StopReason, snapshot: &DiagnosticSnapshot) -> String {
    format!(
        "mriya run: second signal received; {}\n{}",
        render_stop_reason(first),
        render_diagnostic_summary(snapshot)
    )
}
