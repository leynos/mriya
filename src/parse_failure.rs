//! Recording argument-parsing failures in a partial manifest.
//!
//! Clap rejects malformed arguments before either manifest workflow starts, so
//! this module reads the raw argument vector for a manifest destination and
//! writes a partial failure record without changing the CLI diagnostic or the
//! usage exit status.

use std::ffi::OsString;

use clap::{Command, CommandFactory as _, error::Error as ClapError};
use mriya::{
    ManifestMode,
    ManifestWriter,
    RunStatus,
    provenance::{Clock as _, OutcomeRecord, SYSTEM_CLOCK, SYSTEM_RUN_IDS},
};

use crate::commands::start_manifest;

/// The manifest destination a malformed command line names.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct ManifestDestination {
    /// Which command was being parsed.
    pub(crate) mode: ManifestMode,
    /// The destination path, when it is usable.
    pub(crate) path: String,
}

/// Writes a partial failure manifest for a parsing failure, when one applies.
///
/// Returns the manifest failure so the caller can report it after clap's own
/// diagnostic. Help and version output are not failures and never write a
/// manifest.
pub(crate) fn record_parse_failure(error: &ClapError, args: &[OsString]) -> Option<String> {
    if !error.use_stderr() {
        return None;
    }
    let destination = manifest_destination(args)?;
    record_partial_manifest(&destination, &parse_failure_message(error))
        .err()
        .map(|err| err.to_string())
}

/// Writes the partial manifest for `destination`, returning any write error.
fn record_partial_manifest(
    destination: &ManifestDestination,
    message: &str,
) -> Result<(), mriya::ProvenanceError> {
    let mut manifest = start_manifest(destination.mode, &SYSTEM_CLOCK, &SYSTEM_RUN_IDS);
    manifest.set_outcome_at(
        OutcomeRecord::new(RunStatus::Failed, None, Some(message.to_owned())),
        SYSTEM_CLOCK.now_rfc3339(),
    );
    ManifestWriter::new(destination.path.as_str()).write(&manifest)
}

/// Returns the stable manifest message for a clap parse error.
fn parse_failure_message(error: &ClapError) -> String {
    error.kind().as_str().map_or_else(
        || String::from("argument parsing failed"),
        |reason| format!("argument parsing failed: {reason}"),
    )
}

/// Finds the manifest destination a raw argument vector names.
///
/// Scanning stops at `--`, at the first positional argument (the trailing
/// command), and at any value belonging to another value-taking option, so a
/// command argument spelled `--manifest` is never mistaken for Mriya's flag.
/// A repeated `--manifest` resolves to the last occurrence, matching clap's own
/// last-value-wins rule.
pub(crate) fn manifest_destination(args: &[OsString]) -> Option<ManifestDestination> {
    let mut arguments = args.iter();
    let _program = arguments.next()?;
    let subcommand = arguments.next()?.to_str()?;
    let mode = command_mode(subcommand)?;
    let command = crate::cli::Cli::command();
    let definition = command.find_subcommand(subcommand)?;
    let mut scan = ManifestScan {
        definition,
        arguments: &mut arguments,
        found: None,
    };
    scan.find();
    scan.found.map(|path| ManifestDestination { mode, path })
}

/// Maps a subcommand name to the manifest mode it records.
fn command_mode(subcommand: &str) -> Option<ManifestMode> {
    match subcommand {
        "run" => Some(ManifestMode::Run),
        "compare" => Some(ManifestMode::Compare),
        _ => None,
    }
}

/// Walks the arguments after the subcommand for a manifest destination.
struct ManifestScan<'a, 'b> {
    /// The subcommand definition, used to recognise other options' values.
    definition: &'a Command,
    /// Remaining raw arguments.
    arguments: &'a mut std::slice::Iter<'b, OsString>,
    /// The last manifest destination seen so far.
    found: Option<String>,
}

impl ManifestScan<'_, '_> {
    /// Scans arguments until the command separator or the remote command.
    fn find(&mut self) {
        while let Some(argument) = self.arguments.next() {
            let Some(text) = argument.to_str() else {
                return;
            };
            if text == "--" || !text.starts_with('-') {
                return;
            }
            self.consume_option(text);
        }
    }

    /// Records a manifest value or skips another option's value.
    fn consume_option(&mut self, text: &str) {
        let Some(rest) = text.strip_prefix("--") else {
            return;
        };
        let (name, inline) = rest
            .split_once('=')
            .map_or((rest, None), |(name, value)| (name, Some(value)));
        if name == "manifest" {
            let value = inline
                .map(str::to_owned)
                .or_else(|| next_value(self.arguments));
            self.found = value.filter(|path| !path.trim().is_empty());
        } else if inline.is_none() && takes_value(self.definition, name) {
            skip_option_value(self.arguments);
        }
    }
}

/// Returns the next argument's text unless it looks like another option.
///
/// Leaving an option-like token in place keeps a malformed line such as
/// `--manifest --ref baseline=HEAD --manifest out.json` from consuming the
/// later flag while allowing a path that starts with `-` to be written inline
/// as `--manifest=-name`.
fn next_value(arguments: &mut std::slice::Iter<'_, OsString>) -> Option<String> {
    let candidate = arguments.as_slice().first()?.to_str()?;
    if candidate.starts_with('-') {
        return None;
    }
    arguments.next()?.to_str().map(str::to_owned)
}

/// Consumes another option's value unless the next token is option-like.
fn skip_option_value(arguments: &mut std::slice::Iter<'_, OsString>) {
    let Some(candidate) = arguments
        .as_slice()
        .first()
        .and_then(|value| value.to_str())
    else {
        return;
    };
    if !candidate.starts_with('-') {
        arguments.next();
    }
}

/// Reports whether `long` is a long option of `command` that consumes a value.
fn takes_value(command: &Command, long: &str) -> bool {
    command
        .get_arguments()
        .any(|argument| argument.get_long() == Some(long) && argument.get_action().takes_values())
}

#[cfg(test)]
#[path = "parse_failure/tests.rs"]
mod tests;
