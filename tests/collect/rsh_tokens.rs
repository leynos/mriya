//! Helpers for inspecting rsync's encoded `--rsh` option in collection tests.
//!
//! rsync passes the remote-shell command as one quoted string. These helpers
//! split that string back into tokens so tests can assert the exact SSH
//! options without depending on rsync's internal encoding details.

use std::ffi::OsString;

use anyhow::{Result, anyhow};

/// Parses the decoded `--rsh` tokens from an rsync argument vector.
///
/// Returns an error when the arguments contain no `--rsh` option or when its
/// value is not valid UTF-8.
pub(super) fn rsh_tokens(args: &[OsString]) -> Result<Vec<String>> {
    let position = args
        .iter()
        .position(|arg| arg.to_str() == Some("--rsh"))
        .ok_or_else(|| anyhow!("rsync arguments contain --rsh"))?;
    let encoded = args
        .get(position + 1)
        .and_then(|arg| arg.to_str())
        .ok_or_else(|| anyhow!("--rsh has a value"))?;
    Ok(decode_remote_shell(encoded))
}

/// A minimal reference decoder for rsync's remote-shell string, matching the
/// encoder wrapped every token in double quotes.
fn decode_remote_shell(encoded: &str) -> Vec<String> {
    let mut decoder = ShellDecoder::default();
    let mut chars = encoded.chars().peekable();
    while let Some(ch) = chars.next() {
        let skip_next = decoder.consume(ch, chars.peek().copied());
        if skip_next {
            chars.next();
        }
    }
    decoder.finish()
}

/// Incremental decoder for rsync's quoted remote-shell string.
#[derive(Default)]
struct ShellDecoder {
    /// Completed tokens.
    tokens: Vec<String>,
    /// Token currently being assembled.
    current: String,
    /// Whether the decoder is inside a double-quoted run.
    in_quotes: bool,
}

impl ShellDecoder {
    /// Consumes one character and reports whether the following character is
    /// already accounted for (the second quote of an escaped quote).
    fn consume(&mut self, ch: char, peek: Option<char>) -> bool {
        match ch {
            '"' if self.in_quotes && peek == Some('"') => {
                self.current.push('"');
                true
            }
            '"' => {
                self.in_quotes = !self.in_quotes;
                false
            }
            ' ' if !self.in_quotes => {
                self.flush();
                false
            }
            other => {
                self.current.push(other);
                false
            }
        }
    }

    /// Completes the current token when it is non-empty.
    fn flush(&mut self) {
        if !self.current.is_empty() {
            self.tokens.push(std::mem::take(&mut self.current));
        }
    }

    /// Returns the decoded tokens, flushing any unterminated current token.
    fn finish(mut self) -> Vec<String> {
        self.flush();
        self.tokens
    }
}
