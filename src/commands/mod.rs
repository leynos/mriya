//! The CLI's command implementations.
//!
//! Each subcommand lives beside its own helpers. The shared seams, manifest
//! reporting and request-building modules keep `run` and `compare` on one set
//! of dependencies and failure rules.

use std::io::{self, Write as _};

#[cfg(test)]
mod command_seam_tests;
mod compare;
mod init;
mod manifest;
mod request;
mod run;
mod run_execution;
mod seams;

pub(crate) use compare::exec_compare;
pub(crate) use init::exec_init;
#[cfg(test)]
pub(crate) use manifest::record_cli_failure;
pub(crate) use manifest::{
    CacheInputs,
    STAGING_FAILED_MESSAGE,
    SetupRecord,
    finish_setup_failure,
    finish_staging_failure,
    record_manifest_cache,
    record_manifest_request,
    staging_status,
    start_manifest,
    write_manifest,
};
pub(crate) use request::{
    RequestSeams,
    build_backend_and_request_with,
    build_syncer_from_config,
    resolve_command_deadline,
    resolve_request_deadline,
};
#[cfg(test)]
pub(crate) use request::{
    apply_expiry,
    apply_expiry_at,
    apply_instance_overrides_with,
    build_backend_and_request,
    max_lifetime_minutes,
};
pub(crate) use run::exec_run;
pub(crate) use seams::CliSeams;

/// Writes the pending-journal warning to standard error, when one exists.
///
/// A pending journal means earlier resources still need recovery; a failure to
/// check is a warning, not a reason to abandon this command.
pub(crate) fn report_pending_journals(env: &dyn mockable::Env) {
    let mut stderr = io::stderr();
    match crate::cli_state::warn_about_pending_journals(env) {
        Ok(Some(notice)) => {
            let rendered = mriya::presentation::recovery::render_pending_journals_notice(&notice);
            stderr.write_all(rendered.as_bytes()).ok();
        }
        Ok(None) => {}
        Err(error) => {
            writeln!(
                stderr,
                "warning: could not check for pending recovery journals: {error}"
            )
            .ok();
        }
    }
}

/// Writes each non-fatal note to standard error.
pub(crate) fn report_warnings<T: std::fmt::Display>(warnings: &[T]) {
    let mut stderr = io::stderr();
    for warning in warnings {
        writeln!(stderr, "warning: {warning}").ok();
    }
}
