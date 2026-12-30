//! Workload completion-record payloads and nonce extraction.
//!
//! A verified workload invocation carries a per-call nonce that the remote
//! shell wrapper echoes back with the workload's exit status. This module owns
//! the shell payload that emits that record, the helper that renders one for
//! test doubles, and the parser that recovers the nonce from a wrapped command
//! so a scripted runner can answer exactly as the remote wrapper would.

use shell_escape::unix::escape;

/// Prefix that identifies a completion record on the workload's stderr.
pub const COMPLETION_RECORD_PREFIX: &str = "__MRIYA_COMPLETION__:";

/// Builds the wrapped workload payload that emits a completion record.
///
/// Only the workload is wrapped in a child shell. The wrapper runs the
/// workload, captures its exit status, and writes exactly one control record
/// carrying the per-invocation nonce and status to stderr after the workload
/// exits. The workload's own stdout and stderr are inherited unchanged.
///
/// The record is preceded by one newline so it always starts on its own line,
/// even when the workload's stderr did not end with one. Verification removes
/// that synthetic newline together with the record, preserving the workload's
/// exact stderr text.
///
/// The nonce is embedded in the wrapper as a shell-escaped literal, so a value
/// containing quotes or spaces cannot alter the shell text. The wrapper's
/// final status is always zero: the workload's status is carried in the record,
/// while a non-zero wrapper status would mean the record could not be
/// delivered.
///
/// Runs the workload through a POSIX `sh -c` child shell.
///
/// The child shell is `/bin/sh` (`dash` on Ubuntu 24.04), not the login shell,
/// so Bash-only syntax is unsupported unless the workload invokes Bash itself.
/// The wrapper emits one completion record after the workload exits, keeping a
/// workload exit status of 255 distinct from SSH's own status 255.
pub(crate) fn build_completion_wrapper(remote_command: &str, nonce: &str) -> String {
    let escaped_command = escape(remote_command.into());
    let escaped_nonce = escape(nonce.into());
    format!(
        concat!(
            "sh -c {escaped_command}; mriya_status=$?; ",
            "printf '\\n{prefix}%s:%s\\n' {escaped_nonce} \"$mriya_status\" >&2; ",
            "exit 0"
        ),
        escaped_command = escaped_command,
        prefix = COMPLETION_RECORD_PREFIX,
        escaped_nonce = escaped_nonce
    )
}

/// Produces one completion record line for `nonce` and `status`.
///
/// The returned line includes the leading separator newline the wrapper emits,
/// so it can be appended directly to a workload's stderr. Test doubles use it
/// to emulate the remote wrapper; production verification accepts the same
/// shape from the shell wrapper.
///
/// # Parameters
///
/// - `nonce`: per-invocation nonce the record must carry.
/// - `status`: workload exit status to report.
///
/// # Returns
///
/// The complete record, including both the leading separator newline and the
/// trailing newline.
#[must_use]
pub fn completion_record_line(nonce: &str, status: i32) -> String {
    format!("\n{COMPLETION_RECORD_PREFIX}{nonce}:{status}\n")
}

/// Extracts the nonce a completion wrapper expects in its record.
///
/// Test doubles use this to answer a wrapped workload the way the remote
/// wrapper would. The parser understands the shell quoting produced by
/// [`build_completion_wrapper`], so it recovers the exact nonce rather than a
/// best-effort prefix.
pub(crate) fn extract_completion_nonce(command: &str) -> Option<String> {
    let marker = format!("printf '\\n{COMPLETION_RECORD_PREFIX}%s:%s\\n' ");
    let rest = command.split_once(&marker)?.1;
    parse_shell_word(rest)
}

/// Parses one shell-escaped word from the start of `text`.
fn parse_shell_word(text: &str) -> Option<String> {
    let mut parsed = String::new();
    let mut chars = text.chars().peekable();
    while let Some(character) = chars.next() {
        match character {
            ' ' | '\t' | '\n' => break,
            '\'' => {
                let quoted: String = chars.by_ref().take_while(|inner| *inner != '\'').collect();
                parsed.push_str(&quoted);
            }
            '\\' => parsed.push(chars.next()?),
            other => parsed.push(other),
        }
    }
    (!parsed.is_empty()).then_some(parsed)
}
