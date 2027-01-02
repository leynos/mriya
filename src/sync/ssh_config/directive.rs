//! Parsing and rendering of OpenSSH `Include` directives.
//!
//! Only the syntax OpenSSH uses to locate `Include` lines is implemented
//! here: keyword extraction follows `strdelim`, and arguments follow
//! `argv_split` with comment termination. Other configuration lines are left
//! untouched, so a rewritten system configuration keeps every option,
//! `Host`/`Match` block and comment exactly where it was.

/// Leading whitespace before an `Include` keyword.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(super) struct Indent(String);

impl Indent {
    /// Wraps the run of spaces and tabs before the keyword.
    fn new(text: &str) -> Self { Self(text.to_owned()) }

    /// Returns the whitespace text.
    pub(super) const fn as_str(&self) -> &str { self.0.as_str() }
}

/// End-of-line sequence of one configuration line.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(super) enum LineEnding {
    /// Unix newline (`\n`).
    #[default]
    Unix,
    /// Windows newline (`\r\n`).
    Windows,
    /// No terminating newline at end of file.
    None,
}

impl LineEnding {
    /// Returns the exact characters this ending contributes to a line.
    pub(super) const fn as_str(self) -> &'static str {
        match self {
            Self::Unix => "\n",
            Self::Windows => "\r\n",
            Self::None => "",
        }
    }
}

/// One argument of an `Include` directive with OpenSSH quoting removed.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct DirectiveArgument(String);

impl DirectiveArgument {
    /// Wraps one unquoted argument text.
    const fn new(text: String) -> Self { Self(text) }

    /// Builds an argument from already-unquoted text, such as a rewritten
    /// include path.
    pub(super) const fn from_text(text: String) -> Self { Self(text) }

    /// Returns the argument text.
    pub(super) const fn as_str(&self) -> &str { self.0.as_str() }
}

/// A parsed `Include` directive from one configuration line.
pub(super) struct IncludeLine {
    /// Leading whitespace before the keyword.
    pub(super) indent: Indent,
    /// End-of-line sequence (`\n`, `\r\n`, or empty at end of file).
    pub(super) ending: LineEnding,
    /// Arguments after `Include`, with OpenSSH quoting removed.
    pub(super) arguments: Vec<DirectiveArgument>,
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
    let indent = Indent::new(content.get(..indent_len)?);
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
        ending,
        arguments,
    })
}

/// Renders an `Include` directive with every argument quoted for OpenSSH.
pub(super) fn render_include(
    indent: &Indent,
    ending: LineEnding,
    arguments: &[DirectiveArgument],
) -> String {
    let mut line = format!("{}Include", indent.as_str());
    for argument in arguments {
        line.push(' ');
        line.push_str(&quote_argument(argument));
    }
    line.push_str(ending.as_str());
    line
}

/// Splits a line into content and line ending.
fn split_ending(line: &str) -> (&str, LineEnding) {
    if let Some(content) = line.strip_suffix("\r\n") {
        return (content, LineEnding::Windows);
    }
    line.strip_suffix('\n')
        .map_or((line, LineEnding::None), |content| {
            (content, LineEnding::Unix)
        })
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
fn argv_split(text: &str) -> Option<Vec<DirectiveArgument>> {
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
        arguments.push(DirectiveArgument::new(argument));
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
fn quote_argument(argument: &DirectiveArgument) -> String {
    let text = argument.as_str();
    let mut quoted = String::with_capacity(text.len() + 2);
    quoted.push('"');
    for ch in text.chars() {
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

    use super::{DirectiveArgument, Indent, LineEnding, parse_include, render_include};

    /// Parses a test line, panicking with `line` when it is not an include.
    fn parsed(line: &str) -> super::IncludeLine {
        parse_include(line).expect("the line is an include")
    }

    #[test]
    fn parses_case_insensitive_include_with_quoted_arguments() {
        let include = parsed("  Include \"conf.d/*.conf\" 'a b'\n");
        assert_eq!(include.indent.as_str(), "  ");
        let arguments: Vec<&str> = include
            .arguments
            .iter()
            .map(DirectiveArgument::as_str)
            .collect();
        assert_eq!(arguments, vec!["conf.d/*.conf", "a b"]);
        assert_eq!(include.ending, LineEnding::Unix);
    }

    #[test]
    fn parses_crlf_and_unterminated_line_endings() {
        assert_eq!(parsed("Include a.conf\r\n").ending, LineEnding::Windows);
        assert_eq!(parsed("Include a.conf").ending, LineEnding::None);
    }

    #[test]
    fn ignores_comments_and_non_include_lines() {
        assert!(parse_include("# Include foo\n").is_none());
        assert!(parse_include("Host *\n").is_none());
    }

    #[test]
    fn rendered_arguments_round_trip_through_the_parser() {
        let arguments = vec![argument("a b"), argument("q\"uote"), argument("#hash")];
        let rendered = render_include(&Indent::default(), LineEnding::Unix, &arguments);
        let include = parsed(&rendered);
        assert_eq!(include.arguments, arguments);
    }

    /// Builds one test argument.
    fn argument(text: &str) -> DirectiveArgument { DirectiveArgument::new(text.to_owned()) }
}
