//! One-line error reporting for CLI failures.

use std::io::{self, Write};

use mriya::{InitError, VolumeConfigError};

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
    writeln!(target, "{}", render_error(err)).ok();
}

/// Renders `err`, adding operator guidance that belongs to the CLI rather
/// than to the domain error or configuration store.
fn render_error(err: &CliError) -> String {
    match err {
        CliError::Init(InitError::LegacyVolumeConfigured { .. }) => format!(
            concat!(
                "{err}; follow the snapshot export/import steps in ",
                "docs/cache-volume-migration.md; its step 4 records the migrated ",
                "volume ID, so do not create another volume with mriya init afterwards"
            ),
            err = err
        ),
        CliError::Init(InitError::Config(VolumeConfigError::AlreadyConfigured { .. })) => {
            format!("{err}; rerun with --force to replace it")
        }
        CliError::Init(InitError::Config(VolumeConfigError::ChangedSinceCheck { .. })) => format!(
            "{err}; rerun `mriya init --force` so the new value is checked before it is replaced"
        ),
        _ => err.to_string(),
    }
}
