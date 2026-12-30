//! Helpers that turn command-line arguments into values the run workflow uses.
//!
//! The helpers trim overlays, reject unsafe arguments, wrap the remote command
//! in a timeout when one is set, join the rest into one remote command line,
//! and validate and prepare the collection request. Only the last touches the
//! filesystem: it creates an absent destination and refuses a non-empty one
//! before any instance exists. Keeping them apart from the [`crate::CliError`]
//! call sites lets tests exercise them without constructing a backend.

use std::time::Duration;

use camino::Utf8Path;
use mriya::collect::{CollectPath, CollectionPolicy, CollectionRequest};
use shell_escape::unix::escape;

use crate::CliError;

/// Grace period the `timeout` wrapper allows between `SIGTERM` and `SIGKILL`.
const TIMEOUT_KILL_AFTER: &str = "30s";

/// Trims `value`, rejecting it when nothing remains.
///
/// For example, `" DEV1-M "` becomes `DEV1-M` and `"  "` is rejected for
/// `field`.
pub(crate) fn parse_override(field: &'static str, value: &str) -> Result<String, CliError> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return Err(CliError::InvalidOverride {
            field,
            message: String::from("must not be empty or whitespace"),
        });
    }
    Ok(trimmed.to_owned())
}

/// Joins `args` into one shell command, quoting each argument with
/// `shell_escape` so the remote shell sees the original words.
///
/// For example, `["echo", "a b"]` becomes `echo 'a b'`.
pub(crate) fn render_remote_command(args: &[String]) -> String {
    let mut result = String::new();
    let mut first = true;

    for arg in args {
        if first {
            first = false;
        } else {
            result.push(' ');
        }

        let escaped = escape(arg.as_str().into());
        result.push_str(escaped.as_ref());
    }

    result
}

/// Rejects arguments containing ASCII control characters (0x00-0x1F and
/// 0x7F), which are not safe to send in the remote command line.
///
/// For example, `["echo", "ok"]` passes while `["echo", "a\nb"]` returns
/// [`CliError::InvalidCommand`], because a newline would let a caller inject a
/// second command into the remote shell line.
pub(crate) fn validate_command_args(args: &[String]) -> Result<(), CliError> {
    for arg in args {
        if arg
            .chars()
            .any(|ch| matches!(ch, '\u{0000}'..='\u{001F}' | '\u{007F}'))
        {
            return Err(CliError::InvalidCommand(String::from(concat!(
                "command arguments must not contain control characters (ASCII ",
                "0x00-0x1F or 0x7F, e.g. newline, carriage return, tab, NUL)"
            ))));
        }
    }
    Ok(())
}

/// Prefixes `args` with `timeout --kill-after=30s <N>s` when `timeout` is set.
///
/// The wrapper is placed before shell escaping so the remote shell runs it as
/// the command with the workload as its arguments. For example, with
/// `timeout` set to `Some(30)`, `["cargo", "test"]` becomes
/// `timeout --kill-after=30s 30s cargo test` once rendered; `None` leaves the
/// arguments unchanged.
///
/// # Parameters
/// - `args`: the workload argument vector from the command line.
/// - `timeout`: the `--timeout` value in seconds, when supplied.
///
/// # Returns
/// The wrapped argument vector, or a clone of `args` when `timeout` is `None`.
pub(crate) fn command_with_timeout(args: &[String], timeout: Option<u64>) -> Vec<String> {
    let Some(seconds) = timeout else {
        return args.to_vec();
    };
    let mut wrapped = Vec::with_capacity(args.len() + 3);
    wrapped.push(String::from("timeout"));
    wrapped.push(format!("--kill-after={TIMEOUT_KILL_AFTER}"));
    wrapped.push(format!("{seconds}s"));
    wrapped.extend(args.iter().cloned());
    wrapped
}

/// Builds the collection policy for `mriya run` from the CLI digest timeout.
///
/// # Parameters
/// - `digest_timeout`: the `--collect-digest-timeout` value in seconds, when supplied.
///
/// # Returns
/// The default collection policy with its digest timeout replaced when one was
/// supplied.
#[must_use]
pub(crate) fn collection_policy(digest_timeout: Option<u64>) -> CollectionPolicy {
    let mut policy = CollectionPolicy::default();
    if let Some(seconds) = digest_timeout {
        policy.digest_timeout = Duration::from_secs(seconds);
    }
    policy
}

/// Validates `--collect` paths and prepares `--collect-to` into a request.
///
/// Returns `None` when neither option is present, which is the ordinary run.
/// `--collect-to` alone yields a request with no paths, which writes only the
/// manifest. For example, `--collect results --collect-to ./artefacts` creates
/// `./artefacts` when absent and returns a request whose destination is
/// canonical; a relative or unsafe path returns [`CliError::InvalidCollection`]
/// before the destination is touched.
///
/// # Parameters
/// - `collect`: the repeated `--collect` values in declaration order.
/// - `collect_to`: the `--collect-to` directory, when supplied.
///
/// # Returns
/// `None` when no collection option was supplied, or a prepared request.
///
/// # Errors
///
/// Returns [`CliError::InvalidCollection`] when a path breaks a collection
/// path rule, when declared paths collide, when `--collect` is supplied
/// without `--collect-to`, or when the destination cannot be prepared.
pub(crate) fn build_collection_request(
    collect: &[String],
    collect_to: Option<&str>,
) -> Result<Option<CollectionRequest>, CliError> {
    let Some(destination) = collect_to else {
        if collect.is_empty() {
            return Ok(None);
        }
        return Err(CliError::InvalidCollection(String::from(
            "--collect requires --collect-to",
        )));
    };
    let paths = collect
        .iter()
        .map(|raw| CollectPath::parse(raw))
        .collect::<Result<Vec<_>, _>>()
        .map_err(|error| CliError::InvalidCollection(error.to_string()))?;
    let request = CollectionRequest::new(paths, Utf8Path::new(destination))
        .map_err(|error| CliError::InvalidCollection(error.to_string()))?;
    Ok(Some(request))
}
