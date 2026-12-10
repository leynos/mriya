//! Owner-permission policy and result reporting for `mriya recover`.
//!
//! The journal loop lives in the parent module; this module holds the pure
//! decision about whether a recorded owner permits replay and the rendering of
//! a verified recovery.

use std::io::Write;

use camino::Utf8Path;
use mriya::{AllocationTag, CleanupReport, recovery::ProcessIdentity};

/// How a journal's recorded owner permits replay.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum ReplayPermission {
    /// The recorded owner is not running, or no override was needed.
    Allowed,
    /// The recorded owner is still running; the journal is in use.
    Live,
    /// No owner could be recorded, so the journal may belong to a live run.
    Unidentified,
}

/// Decides whether a journal's owner permits replay.
///
/// A journal without an owner cannot distinguish a live run from an abandoned
/// one on hosts where `/proc` is unavailable, so it is replayed only when the
/// operator asserted with `force` that no run owns it. A journal whose owner is
/// demonstrably alive is skipped even then.
pub(super) fn replay_permission(owner: Option<ProcessIdentity>, force: bool) -> ReplayPermission {
    match owner {
        Some(identity) if identity.is_alive() => ReplayPermission::Live,
        Some(_) => ReplayPermission::Allowed,
        None if force => ReplayPermission::Allowed,
        None => ReplayPermission::Unidentified,
    }
}

/// Builds the diagnostic for an ownerless journal kept without `--force`.
pub(super) fn ownerless_journal_diagnostic(path: &Utf8Path) -> String {
    format!(
        "keeping {path}: its owning process could not be identified, so it may belong to a \
         live run; confirm no run owns it and rerun `mriya recover --force`"
    )
}

/// Prints the result of one verified recovery.
pub(super) fn report_recovered(
    stdout: &mut impl Write,
    tag: &AllocationTag,
    report: &CleanupReport,
    configured: Option<&str>,
) {
    writeln!(stdout, "recovered {tag}").ok();
    for resource in &report.removed {
        writeln!(stdout, "  removed {resource}").ok();
    }
    for resource in &report.preserved {
        writeln!(
            stdout,
            "  retained {resource}; configure it with default_volume_id = \"{id}\" \
             or SCW_DEFAULT_VOLUME_ID={id}",
            id = resource.id()
        )
        .ok();
        if configured != Some(resource.id()) {
            writeln!(
                stdout,
                "  the journal is kept until {id} is recorded in configuration",
                id = resource.id()
            )
            .ok();
        }
    }
    for warning in &report.warnings {
        writeln!(stdout, "  warning: {warning}").ok();
    }
}
