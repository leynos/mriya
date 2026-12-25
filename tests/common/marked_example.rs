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
//! line, a marker not followed by a fence, and an unterminated fence, so a
//! renamed or broken example cannot silently disappear from its test.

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

/// Reads the opening fence after a marker, skipping blank lines.
fn opening_fence<'a>(
    lines: &mut impl Iterator<Item = &'a str>,
    id: &str,
) -> Result<&'a str, String> {
    loop {
        let candidate = lines
            .next()
            .ok_or_else(|| format!("marker {id} should be followed by a fence"))?;
        if !candidate.trim().is_empty() {
            return Ok(candidate);
        }
    }
}

/// Reads a fenced body until its closing fence.
fn fenced_body<'a>(lines: &mut impl Iterator<Item = &'a str>, id: &str) -> Result<String, String> {
    let mut body = String::new();
    for line in lines {
        if line.trim() == "```" {
            return Ok(body);
        }
        body.push_str(line);
        body.push('\n');
    }
    Err(format!("unterminated fence for {id}"))
}

/// Extracts every marked example, rejecting malformed, duplicate and
/// unterminated entries.
///
/// # Errors
///
/// Returns a description of the first malformed marker or fence.
pub fn marked_examples(markdown: &str) -> Result<Vec<MarkedExample>, String> {
    let mut examples = Vec::new();
    let mut seen = BTreeSet::new();
    let mut lines = markdown.lines();
    while let Some(line) = lines.next() {
        if !is_marker_line(line) {
            continue;
        }
        let identifier = marker_identifier(line)
            .ok_or_else(|| format!("malformed tested-example marker: {line}"))?;
        if !seen.insert(identifier.to_owned()) {
            return Err(format!("duplicate tested-example identifier {identifier}"));
        }
        let fence = opening_fence(&mut lines, identifier)?;
        let language = fence.strip_prefix("```").ok_or_else(|| {
            format!("marker {identifier} should be followed by a fence, got {fence:?}")
        })?;
        let body = fenced_body(&mut lines, identifier)?;
        examples.push(MarkedExample {
            identifier: identifier.to_owned(),
            language: language.to_owned(),
            body,
        });
    }
    Ok(examples)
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
}
