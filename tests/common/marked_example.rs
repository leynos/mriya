//! Extraction of fenced examples marked with `tested-example` identifiers.
//!
//! A documentation example that a test executes carries a marker comment on
//! the line before its fence:
//!
//! ```text
//! <!-- tested-example: example-id -->
//! ```sh
//! ...
//! ```
//! ```
//!
//! The helper fails on a missing identifier, a duplicate, a malformed marker
//! line, a marker not followed by a fence, an unterminated fence, and any
//! opening fence that no marker immediately precedes, so an unmarked example
//! cannot silently escape the test suite.

use std::collections::BTreeSet;

/// Prefix every tested-example marker line starts with.
const MARKER_PREFIX: &str = "<!-- tested-example:";
/// Suffix every tested-example marker line ends with.
const MARKER_SUFFIX: &str = " -->";

/// One fenced example extracted from Markdown.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct MarkedExample {
    /// Stable identifier from the marker comment.
    pub identifier: String,
    /// Language tag after the opening fence.
    pub language: String,
    /// Fence body, with a trailing newline on each line.
    pub body: String,
}

/// Returns the identifier when `line` is a well-formed marker.
fn marker_identifier(line: &str) -> Option<&str> {
    line.strip_prefix(MARKER_PREFIX)
        .and_then(|rest| rest.strip_suffix(MARKER_SUFFIX))
        .map(str::trim)
        .filter(|identifier| !identifier.is_empty())
}

/// Reports whether `line` begins a marker comment at all.
fn is_marker_line(line: &str) -> bool { line.trim_start().starts_with(MARKER_PREFIX) }

/// Returns the backtick run at the start of `trimmed` when it is a fence
/// delimiter of at least three backticks, or `None` otherwise.
fn fence_run(trimmed: &str) -> Option<usize> {
    let ticks = trimmed.bytes().take_while(|byte| *byte == b'`').count();
    (ticks >= 3).then_some(ticks)
}

/// Reports whether `line` can open a fenced block.
///
/// An opening fence is a run of at least three backticks followed by an
/// optional language tag that contains no backticks.
fn opening_fence_length(line: &str) -> Option<usize> {
    let trimmed = line.trim_start();
    let ticks = fence_run(trimmed)?;
    let language = trimmed.get(ticks..)?;
    (!language.contains('`')).then_some(ticks)
}

/// Reports whether `line` closes a fence opened with `opening_ticks`.
fn is_closing_fence(line: &str, opening_ticks: usize) -> bool {
    let trimmed = line.trim();
    fence_run(trimmed).is_some_and(|ticks| ticks >= opening_ticks && ticks == trimmed.len())
}

/// Extracts every marked example, rejecting malformed, duplicate,
/// unterminated and unmarked entries.
///
/// # Errors
///
/// Returns a description of the first malformed marker, the first unmarked
/// opening fence, or the first unterminated fence.
pub fn marked_examples(markdown: &str) -> Result<Vec<MarkedExample>, String> {
    let mut examples = Vec::new();
    let mut seen = BTreeSet::new();
    let mut lines = markdown.lines().enumerate();
    while let Some((line_number, line)) = lines.next() {
        if !is_marker_line(line) {
            reject_unmarked_fence(line, line_number)?;
            continue;
        }
        let identifier = marker_identifier(line)
            .ok_or_else(|| format!("malformed tested-example marker: {line}"))?;
        if !seen.insert(identifier.to_owned()) {
            return Err(format!("duplicate tested-example identifier {identifier}"));
        }
        let (language, body) = read_marked_block(&mut lines, identifier)?;
        examples.push(MarkedExample {
            identifier: identifier.to_owned(),
            language,
            body,
        });
    }
    Ok(examples)
}

/// Fails when an unmarked opening fence is encountered.
fn reject_unmarked_fence(line: &str, line_number: usize) -> Result<(), String> {
    if opening_fence_length(line).is_some() {
        return Err(format!(
            "unmarked fence at line {}: precede it with a tested-example marker",
            line_number + 1
        ));
    }
    Ok(())
}

/// Reads the fence after a marker and returns its language tag and body.
fn read_marked_block<'a>(
    lines: &mut impl Iterator<Item = (usize, &'a str)>,
    identifier: &str,
) -> Result<(String, String), String> {
    let fence = next_nonblank_line(lines)
        .ok_or_else(|| format!("marker {identifier} should be followed by a fence"))?;
    let opening_ticks = opening_fence_length(fence).ok_or_else(|| {
        format!("marker {identifier} should be followed by a fence, got {fence:?}")
    })?;
    let language = fence
        .trim_start()
        .get(opening_ticks..)
        .unwrap_or_default()
        .to_owned();
    let body = collect_fence_body(lines, opening_ticks, identifier)?;
    Ok((language, body))
}

/// Skips blank lines and returns the next non-blank line.
fn next_nonblank_line<'a>(lines: &mut impl Iterator<Item = (usize, &'a str)>) -> Option<&'a str> {
    lines
        .by_ref()
        .map(|(_, candidate)| candidate)
        .find(|candidate| !candidate.trim().is_empty())
}

/// Collects lines until the matching closing fence.
fn collect_fence_body<'a>(
    lines: &mut impl Iterator<Item = (usize, &'a str)>,
    opening_ticks: usize,
    identifier: &str,
) -> Result<String, String> {
    let mut body = String::new();
    for (_, candidate) in lines.by_ref() {
        if is_closing_fence(candidate, opening_ticks) {
            return Ok(body);
        }
        body.push_str(candidate);
        body.push('\n');
    }
    Err(format!("unterminated fence for {identifier}"))
}

/// Extracts one marked example by identifier.
///
/// # Errors
///
/// Returns a description when the identifier is missing or the Markdown is
/// malformed.
pub fn marked_example(markdown: &str, identifier: &str) -> Result<MarkedExample, String> {
    let examples = marked_examples(markdown)?;
    examples
        .into_iter()
        .find(|example| example.identifier == identifier)
        .ok_or_else(|| format!("missing tested-example {identifier}"))
}

#[cfg(test)]
mod tests {
    //! The helper rejects each malformed shape it promises to catch.

    use super::*;

    #[test]
    fn extracts_a_marked_fence() {
        let markdown = concat!(
            "text\n",
            "<!-- tested-example: demo -->\n",
            "\n",
            "```sh\n",
            "echo ok\n",
            "```\n",
        );
        let example = marked_example(markdown, "demo").expect("example extracts");
        assert_eq!(example.language, "sh");
        assert_eq!(example.body, "echo ok\n");
    }

    #[test]
    fn rejects_a_malformed_marker() {
        let markdown = "<!-- tested-example: -->\n\n```sh\necho ok\n```\n";
        let error = marked_examples(markdown).expect_err("empty identifier is malformed");
        assert!(error.contains("malformed"), "{error}");
    }

    #[test]
    fn rejects_a_duplicate_identifier() {
        let markdown = concat!(
            "<!-- tested-example: demo -->\n```sh\necho one\n```\n",
            "<!-- tested-example: demo -->\n```sh\necho two\n```\n",
        );
        let error = marked_examples(markdown).expect_err("duplicates are rejected");
        assert!(error.contains("duplicate"), "{error}");
    }

    #[test]
    fn rejects_a_missing_fence() {
        let markdown = "<!-- tested-example: demo -->\ntext\n";
        let error = marked_examples(markdown).expect_err("a missing fence is rejected");
        assert!(error.contains("should be followed by a fence"), "{error}");
    }

    #[test]
    fn rejects_an_unterminated_fence() {
        let markdown = "<!-- tested-example: demo -->\n```sh\necho ok\n";
        let error = marked_examples(markdown).expect_err("an unterminated fence is rejected");
        assert!(error.contains("unterminated"), "{error}");
    }

    #[test]
    fn rejects_an_unmarked_fence_beside_a_marked_example() {
        let markdown = concat!(
            "<!-- tested-example: demo -->\n```sh\necho ok\n```\n",
            "text\n```sh\necho unmarked\n```\n",
        );
        let error = marked_examples(markdown).expect_err("an unmarked fence is rejected");
        assert!(error.contains("unmarked fence"), "{error}");
    }

    #[test]
    fn rejects_an_unmarked_fence_before_a_marked_example() {
        let markdown = concat!(
            "```text\nplain\n```\n",
            "<!-- tested-example: demo -->\n```sh\necho ok\n```\n",
        );
        let error = marked_examples(markdown).expect_err("an unmarked fence is rejected");
        assert!(error.contains("unmarked fence"), "{error}");
    }

    #[test]
    fn a_longer_fence_allows_inner_fence_delimiters() {
        // A four-backtick fence may contain three-backtick lines in its body;
        // only a run of at least four backticks closes it.
        let markdown = concat!(
            "<!-- tested-example: demo -->\n",
            "````sh\n",
            "echo ok\n",
            "```\n",
            "````\n",
        );
        let example = marked_example(markdown, "demo").expect("example extracts");
        assert_eq!(example.body, "echo ok\n```\n");
        assert_eq!(example.language, "sh");
    }
}
