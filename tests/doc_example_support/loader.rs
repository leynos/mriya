//! Loads marked examples from a user-facing document.
//!
//! The documentation style guide requires every fenced example in a
//! user-facing document to carry a `<!-- tested-example: <id> -->` marker and
//! to be loaded from the published document rather than copied into a fixture.
//! This module is the parser the suite uses; it rejects an unmarked,
//! unterminated or duplicated example.

use std::collections::BTreeSet;

use camino::Utf8Path;
use cap_std::{ambient_authority, fs_utf8::Dir};

/// The user-facing document whose examples are contracted by this suite.
pub(crate) const USER_GUIDE: &str = "docs/users-guide.md";

/// A fence delimiter: the marker character and its run length.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct Delimiter {
    /// Marker character, either a backtick or a tilde.
    marker: char,
    /// Number of markers in the run.
    length: usize,
}

/// Returns the delimiter when `line` is a fence line.
fn delimiter(line: &str) -> Option<Delimiter> {
    let trimmed = line.trim_start();
    let marker = trimmed.chars().next()?;
    if marker != '`' && marker != '~' {
        return None;
    }
    let length = trimmed.chars().take_while(|value| *value == marker).count();
    (length >= 3).then_some(Delimiter { marker, length })
}

/// Reports whether `line` closes a fence opened with `opening`.
fn closes(line: &str, opening: Delimiter) -> bool {
    let trimmed = line.trim();
    !trimmed.is_empty()
        && trimmed.chars().all(|value| value == opening.marker)
        && trimmed.chars().count() >= opening.length
}

/// One marked fenced example from a document.
#[derive(Debug)]
pub(crate) struct Fence {
    /// Stable identifier from the preceding marker.
    pub(crate) id: String,
    /// Info string following the opening fence, such as `bash`.
    pub(crate) language: String,
    /// Text between the fences.
    pub(crate) body: String,
}

/// Reads and parses the marked examples in `path`.
fn load(path: &Utf8Path) -> Result<Vec<Fence>, String> {
    let parent = path.parent().unwrap_or_else(|| Utf8Path::new("."));
    let name = path
        .file_name()
        .ok_or_else(|| format!("{path} has no file name"))?;
    let dir = Dir::open_ambient_dir(parent, ambient_authority())
        .map_err(|error| format!("opening {parent}: {error}"))?;
    let text = dir
        .read_to_string(name)
        .map_err(|error| format!("reading {path}: {error}"))?;
    parse(&text)
}

/// Parses marked fences out of `text`, rejecting every marker violation.
fn parse(text: &str) -> Result<Vec<Fence>, String> {
    let mut fences = Vec::new();
    let mut ids = BTreeSet::new();
    let mut pending: Option<String> = None;
    let mut lines = text.lines().enumerate();
    while let Some((index, line)) = lines.next() {
        let line_number = index + 1;
        if let Some(id) = marker_id(line, line_number, &mut ids)? {
            if let Some(orphan) = pending.replace(id) {
                return Err(format!("example {orphan} has a marker but no fence"));
            }
            continue;
        }
        let Some(opening) = delimiter(line) else {
            if !line.trim().is_empty()
                && let Some(orphan) = pending.take()
            {
                return Err(format!("example {orphan} has a marker but no fence"));
            }
            continue;
        };
        let trimmed = line.trim_start();
        let info: String = trimmed.chars().skip(opening.length).collect();
        let id = pending
            .take()
            .ok_or_else(|| format!("line {line_number}: a fence has no tested-example marker"))?;
        fences.push(read_fence(
            &mut lines,
            id,
            info.trim(),
            Opening {
                delimiter: opening,
                line: line_number,
            },
        )?);
    }
    pending.map_or(Ok(fences), |id| {
        Err(format!("example {id} has a marker but no fence"))
    })
}

/// Returns the identifier on a marker line, recording it as seen.
fn marker_id(
    line: &str,
    line_number: usize,
    ids: &mut BTreeSet<String>,
) -> Result<Option<String>, String> {
    let Some(rest) = line.trim().strip_prefix("<!-- tested-example:") else {
        return Ok(None);
    };
    let id = rest.trim().trim_end_matches("-->").trim().to_owned();
    if id.is_empty() {
        return Err(format!("line {line_number}: the marker has no identifier"));
    }
    if !ids.insert(id.clone()) {
        return Err(format!("line {line_number}: duplicate identifier {id}"));
    }
    Ok(Some(id))
}

/// Where a fence opened.
#[derive(Clone, Copy)]
struct Opening {
    /// Delimiter that must close it.
    delimiter: Delimiter,
    /// Line number of the opening fence.
    line: usize,
}

/// Reads one fence body after its opening line.
fn read_fence(
    lines: &mut std::iter::Enumerate<std::str::Lines<'_>>,
    id: String,
    language: &str,
    opening: Opening,
) -> Result<Fence, String> {
    let mut body = String::new();
    for (_, line) in lines.by_ref() {
        if closes(line, opening.delimiter) {
            return Ok(Fence {
                id,
                language: language.to_owned(),
                body,
            });
        }
        body.push_str(line);
        body.push('\n');
    }
    Err(format!(
        "line {}: example {id} is unterminated",
        opening.line
    ))
}

/// Loads the user-guide examples, reporting the reason they cannot load.
pub(crate) fn user_guide_examples() -> Result<Vec<Fence>, String> {
    load(Utf8Path::new(USER_GUIDE))
}
