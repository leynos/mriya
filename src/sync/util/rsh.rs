//! Encoding for rsync's remote-shell command string.
//!
//! The value passed to rsync's `--rsh` option is a command string that rsync
//! parses itself. It is not a shell command, and no shell quotes or expands it
//! before rsync does. The parser in upstream `main.c` (`do_cmd`) splits the
//! string on single ASCII spaces only, and treats `"` and `'` as quote
//! delimiters. Inside a quoted region, two consecutive copies of the active
//! quote character encode one literal copy of it; a lone copy closes the
//! region. Backslashes have no special meaning, and tabs and newlines are
//! ordinary characters that do not split tokens. A quoted region left open at
//! the end of the string is a syntax error.
//!
//! Wrapping every token in double quotes and doubling each embedded double
//! quote therefore delivers the token to the transport as one argument, while
//! leaving spaces, tabs, single quotes and backslashes untouched. This is not
//! POSIX shell quoting: shell-escaping helpers target a shell, and rsync never
//! runs one on this string.
//!
//! The encoding prevents the argument injection described by CWE-88: without
//! it, a configured path containing a space or option syntax such as
//! `-o ProxyCommand=...` splits into extra arguments to the transport.

/// Encodes one token as a double-quoted rsync remote-shell argument.
///
/// Every `"` is doubled so rsync's parser reads it as a literal quote rather
/// than the end of the quoted region. All other characters, including spaces,
/// tabs, single quotes and backslashes, are copied verbatim because rsync
/// gives them no special meaning inside double quotes.
///
/// ```text
/// encode_token("ssh")       -> "\"ssh\""
/// encode_token("/key -o x") -> "\"/key -o x\""
/// encode_token("/key\"x")   -> "\"/key\"\"x\""
/// ```
fn encode_token(token: &str) -> String {
    let mut encoded = String::with_capacity(token.len() + 2);
    encoded.push('"');
    for character in token.chars() {
        if character == '"' {
            encoded.push('"');
        }
        encoded.push(character);
    }
    encoded.push('"');
    encoded
}

/// Encodes `tokens` as one rsync remote-shell command string.
///
/// The encoded tokens are joined with single ASCII spaces, the only separator
/// rsync's parser recognizes.
///
/// ```text
/// encode_remote_shell(&["ssh", "-p", "2222"])
///   -> "\"ssh\" \"-p\" \"2222\""
/// ```
pub(crate) fn encode_remote_shell<S: AsRef<str>>(tokens: &[S]) -> String {
    tokens
        .iter()
        .map(|token| encode_token(token.as_ref()))
        .collect::<Vec<_>>()
        .join(" ")
}

/// A quoted region left open at the end of a remote-shell string.
#[cfg(test)]
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum DecodeError {
    /// rsync would report a "Missing trailing-..." syntax error.
    UnmatchedQuote {
        /// The quote character that was still open.
        quote: char,
    },
}

/// Decodes a remote-shell string with a reference implementation of rsync's
/// parser.
///
/// This mirrors the quote-state loop in upstream `main.c` `do_cmd`: tokens
/// are split on single spaces, `"` and `'` delimit quoted regions, a doubled
/// quote inside its own region is one literal quote, and every other character
/// is literal. It exists so tests can compare the encoder against rsync's
/// documented parsing rules rather than against the encoder's own assumptions.
///
/// ```text
/// decode_remote_shell("\"ssh\" \"-i\" \"/keys/a b\"")
///   -> Ok(vec!["ssh", "-i", "/keys/a b"])
/// decode_remote_shell("\"unterminated")
///   -> Err(DecodeError::UnmatchedQuote { quote: '"' })
/// ```
///
/// # Errors
///
/// Returns [`DecodeError::UnmatchedQuote`] when the string ends inside a
/// quoted region, matching rsync's syntax error for the same input.
#[cfg(test)]
pub(crate) fn decode_remote_shell(encoded: &str) -> Result<Vec<String>, DecodeError> {
    let characters: Vec<char> = encoded.chars().collect();
    let mut tokens = Vec::new();
    let mut position = 0;

    while let Some(&character) = characters.get(position) {
        if character == ' ' {
            position += 1;
            continue;
        }

        let (token, next) = decode_token(&characters, position)?;
        tokens.push(token);
        position = next;
    }

    Ok(tokens)
}

/// Returns whether `character` delimits an rsync remote-shell token.
#[cfg(test)]
const fn is_quote(character: char) -> bool { character == '"' || character == '\'' }

/// Decodes one token starting at `start`.
///
/// Returns the token and the position of the space or end that terminated it,
/// so the caller can skip the separator without examining it twice.
#[cfg(test)]
fn decode_token(characters: &[char], start: usize) -> Result<(String, usize), DecodeError> {
    let mut token = String::new();
    let mut quote = None;
    let mut position = start;

    while let Some(&character) = characters.get(position) {
        match quote {
            None if character == ' ' => return Ok((token, position)),
            None if is_quote(character) => {
                quote = Some(character);
                position += 1;
            }
            Some(open) if character == open => {
                // Two consecutive copies of the active quote encode one
                // literal; a lone copy closes the quoted region.
                if characters.get(position + 1) == Some(&open) {
                    token.push(character);
                    position += 2;
                } else {
                    quote = None;
                    position += 1;
                }
            }
            _ => {
                token.push(character);
                position += 1;
            }
        }
    }

    quote.map_or(Ok((token, position)), |open| {
        Err(DecodeError::UnmatchedQuote { quote: open })
    })
}
