//! Parsing and rendering of OpenSSH `Include` directives.
//!
//! Only the syntax OpenSSH uses to locate `Include` lines is implemented
//! here: keyword extraction follows `strdelim`, and arguments follow
//! `argv_split` with comment termination. Other configuration lines are left
//! untouched, so a rewritten system configuration keeps every option,
//! `Host`/`Match` block and comment exactly where it was.

/// A parsed `Include` directive from one configuration line.
pub(super) struct IncludeLine {
    /// Leading whitespace before the keyword.
    pub(super) indent: String,
    /// End-of-line sequence (`\n`, `\r\n`, or empty at end of file).
    pub(super) ending: String,
    /// Arguments after `Include`, with OpenSSH quoting removed.
    pub(super) arguments: Vec<String>,
}

/// Parses one complete line, returning its `Include` arguments when the line
/// is an active `Include` directive.
///
/// Returns `None` for every other line, including comments and malformed
/// directives, so the caller preserves those lines verbatim and leaves any
/// syntax error to the SSH client.
pub(super) fn parse_include(line: &str) -> Option<IncludeLine> {
    let (content, ending) = split_ending(line);
    let (indent_len, remainder) = leading_whitespace(content);
    let indent = content.get(..indent_len)?.to_owned();
    let trimmed = remainder.trim_end_matches([' ', '\t', '\r']);
    if trimmed.is_empty() || trimmed.starts_with('#') {
        return None;
    }
    let (keyword, arguments_text) = split_keyword(trimmed)?;
    if !keyword.eq_ignore_ascii_case("include") {
        return None;
    }
    let arguments = argv_split(arguments_text)?;
    if arguments.is_empty() {
        return None;
    }
    Some(IncludeLine {
        indent,
        ending: ending.to_owned(),
        arguments,
    })
}

/// Renders an `Include` directive with every argument quoted for OpenSSH.
pub(super) fn render_include(indent: &str, ending: &str, arguments: &[String]) -> String {
    let mut line = format!("{indent}Include");
    for argument in arguments {
        line.push(' ');
        line.push_str(&quote_argument(argument));
    }
    line.push_str(ending);
    line
}

/// Splits a line into content and line ending.
fn split_ending(line: &str) -> (&str, &str) {
    if let Some(content) = line.strip_suffix("\r\n") {
        return (content, "\r\n");
    }
    line.strip_suffix('\n')
        .map_or((line, ""), |content| (content, "\n"))
}

/// Returns the byte length and remainder after leading spaces and tabs.
fn leading_whitespace(line: &str) -> (usize, &str) {
    let trimmed = line.trim_start_matches([' ', '\t']);
    let length = line.len().saturating_sub(trimmed.len());
    (length, trimmed)
}

/// Splits the keyword from the remainder of a configuration line.
///
/// Mirrors `strdelim`'s whitespace, quote and single `=` separator rules.
fn split_keyword(line: &str) -> Option<(String, &str)> {
    let bytes = line.as_bytes();
    let mut index = 0;
    while let Some(byte) = bytes.get(index) {
        if matches!(byte, b' ' | b'\t' | b'"' | b'=') {
            break;
        }
        index += 1;
    }
    if index == 0 {
        return None;
    }
    let keyword = line.get(..index)?.to_owned();
    let mut rest = line.get(index..)?;
    if rest.starts_with('=') {
        rest = rest.get(1..)?;
    }
    rest = rest.trim_start_matches([' ', '\t']);
    if rest.starts_with('=') {
        rest = rest.get(1..)?;
        rest = rest.trim_start_matches([' ', '\t']);
    }
    Some((keyword, rest))
}

/// Splits OpenSSH's argument syntax into unquoted arguments.
///
/// Returns `None` when a quote is left open, matching OpenSSH's rejection of
/// an invalid line.
fn argv_split(text: &str) -> Option<Vec<String>> {
    let chars: Vec<char> = text.chars().collect();
    let mut arguments = Vec::new();
    let mut index = 0;
    while index < chars.len() {
        let ch = chars.get(index).copied()?;
        if ch == ' ' || ch == '\t' {
            index += 1;
            continue;
        }
        if ch == '#' {
            break;
        }
        let (argument, next) = split_argument(&chars, index)?;
        arguments.push(argument);
        index = next;
    }
    Some(arguments)
}

/// Reads one unquoted argument starting at `start`, returning it and the index
/// where the argument ends.
fn split_argument(chars: &[char], start: usize) -> Option<(String, usize)> {
    let mut state = ArgumentState::new(start);
    while let Some(&ch) = chars.get(state.index) {
        if let Some(next) = step_argument(&mut state, chars, ch) {
            state.index = next;
            if state.done {
                break;
            }
        }
    }
    if state.quote.is_some() {
        return None;
    }
    Some((state.argument, state.index))
}

/// Mutable parsing state for one argument.
struct ArgumentState {
    /// Characters accumulated so far.
    argument: String,
    /// Current quoting character, if inside quotes.
    quote: Option<char>,
    /// Next character index to inspect.
    index: usize,
    /// Whether the argument has ended at whitespace.
    done: bool,
}

impl ArgumentState {
    /// Creates parser state at `start`.
    const fn new(start: usize) -> Self {
        Self {
            argument: String::new(),
            quote: None,
            index: start,
            done: false,
        }
    }
}

/// Consumes one character, returning the next index to visit.
///
/// A trailing backslash escape consumes two characters; whitespace outside
/// quotes ends the argument and sets `state.done`.
fn step_argument(state: &mut ArgumentState, chars: &[char], ch: char) -> Option<usize> {
    let is_space = ch == ' ' || ch == '\t';
    if is_space && state.quote.is_none() {
        state.done = true;
        return Some(state.index);
    }
    if ch == '\\' {
        let escaped = chars.get(state.index + 1).copied();
        if escaped.is_some_and(|value| is_escapable(value, state.quote.is_none())) {
            state.argument.push(escaped?);
            return Some(state.index + 2);
        }
    }
    if ch == '"' || ch == '\'' {
        update_quote(state, ch);
        return Some(state.index + 1);
    }
    state.argument.push(ch);
    Some(state.index + 1)
}

/// Opens a quote when outside quotes, or closes it when `ch` matches.
fn update_quote(state: &mut ArgumentState, ch: char) {
    if state.quote.is_none() {
        state.quote = Some(ch);
    } else if state.quote == Some(ch) {
        state.quote = None;
    }
}

/// Reports whether a backslash may escape `value` in the current quoting
/// state.
const fn is_escapable(value: char, unquoted: bool) -> bool {
    matches!(value, '\'' | '"' | '\\') || (unquoted && value == ' ')
}

/// Quotes one argument so OpenSSH's `argv_split` reads it back verbatim.
fn quote_argument(argument: &str) -> String {
    let mut quoted = String::with_capacity(argument.len() + 2);
    quoted.push('"');
    for ch in argument.chars() {
        if matches!(ch, '\\' | '"') {
            quoted.push('\\');
        }
        quoted.push(ch);
    }
    quoted.push('"');
    quoted
}

#[cfg(test)]
mod tests {
    //! Unit tests for the directive parser.

    use super::{parse_include, render_include};

    #[test]
    fn parses_case_insensitive_include_with_quoted_arguments() {
        let parsed = parse_include("  Include \"conf.d/*.conf\" 'a b'\n").expect("include");
        assert_eq!(parsed.indent, "  ");
        assert_eq!(parsed.arguments, vec!["conf.d/*.conf", "a b"]);
        assert_eq!(parsed.ending, "\n");
    }

    #[test]
    fn ignores_comments_and_non_include_lines() {
        assert!(parse_include("# Include foo\n").is_none());
        assert!(parse_include("Host *\n").is_none());
    }

    #[test]
    fn rendered_arguments_round_trip_through_the_parser() {
        let arguments = vec![
            String::from("a b"),
            String::from("q\"uote"),
            String::from("#hash"),
        ];
        let rendered = render_include("", "\n", &arguments);
        let parsed = parse_include(&rendered).expect("rendered line parses");
        assert_eq!(parsed.arguments, arguments);
    }
}
