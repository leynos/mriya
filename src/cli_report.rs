//! One-line error reporting for CLI failures.

use std::io::{self, Write};

use super::CliError;

/// Writes `err` to standard error.
///
/// For example, a configuration failure appears on stderr as one line and the
/// process then exits 1, so a script can detect the failure from the status.
pub(super) fn report_error(err: &CliError) { write_error(io::stderr(), err); }

/// Writes `err` as a single line to `target`, ignoring write failures so a
/// closed stream cannot mask the original error.
///
/// For example, writing to an open buffer appends `"<message>\n"`, while a
/// writer that fails consumes the error instead of panicking, so the caller
/// still reports the original failure and exits 1.
pub(super) fn write_error(mut target: impl Write, err: &CliError) {
    writeln!(target, "{err}").ok();
}
