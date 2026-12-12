//! Loads the marked examples from the user guide and exercises them.
//!
//! The documentation style guide requires every fenced example in a
//! user-facing document to carry a `<!-- tested-example: <id> -->` marker and
//! to be loaded from the published document rather than copied into a fixture.
//! This suite is that loader: it rejects an unmarked, unterminated or
//! duplicated example, then checks the TOML examples against the real
//! configuration types and the shell examples with `bash -n`.

use std::{collections::BTreeSet, process::Command};

use camino::Utf8Path;
use cap_std::{ambient_authority, fs_utf8::Dir};
use mriya::ScalewayBackendError;
#[cfg(unix)]
use tempfile::TempDir;

#[path = "doc_example_support/checks.rs"]
mod checks;

use checks::{check_init_example, check_root_level_toml_examples, check_scaleway_example};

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
            Opening {
                delimiter: opening,
                line: line_number,
                id,
                language: info.trim(),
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
    let Some(closed) = rest.trim().strip_suffix("-->") else {
        return Err(format!(
            "line {line_number}: the marker is missing its closing -->"
        ));
    };
    let id = closed.trim().to_owned();
    if id.is_empty() {
        return Err(format!("line {line_number}: the marker has no identifier"));
    }
    if !ids.insert(id.clone()) {
        return Err(format!("line {line_number}: duplicate identifier {id}"));
    }
    Ok(Some(id))
}

/// Where a fence opened, and the example it belongs to.
struct Opening<'a> {
    /// Delimiter that must close it.
    delimiter: Delimiter,
    /// Line number of the opening fence.
    line: usize,
    /// Identifier from the marker.
    id: String,
    /// Info string following the opening fence, such as `bash`.
    language: &'a str,
}

/// Reads one fence body after its opening line.
fn read_fence(
    lines: &mut std::iter::Enumerate<std::str::Lines<'_>>,
    opening: Opening<'_>,
) -> Result<Fence, String> {
    let mut body = String::new();
    for (_, line) in lines.by_ref() {
        if closes(line, opening.delimiter) {
            return Ok(Fence {
                id: opening.id,
                language: opening.language.to_owned(),
                body,
            });
        }
        body.push_str(line);
        body.push('\n');
    }
    Err(format!(
        "line {}: example {} is unterminated",
        opening.line, opening.id
    ))
}

/// Loads the user-guide examples, reporting the reason they cannot load.
pub(crate) fn user_guide_examples() -> Result<Vec<Fence>, String> {
    load(Utf8Path::new(USER_GUIDE))
}

#[test]
fn every_user_guide_fence_is_marked_and_unique() {
    let fences = user_guide_examples().expect("the user guide examples should load");
    assert!(
        fences.len() >= 13,
        "the guide should still carry its examples, found {}",
        fences.len()
    );
    for fence in &fences {
        assert!(
            !fence.body.trim().is_empty(),
            "example {} should not be empty",
            fence.id
        );
    }
}

/// Parses one TOML fence, naming the example on failure.
fn parse_toml_fence(fence: &Fence) -> toml::Value {
    match toml::from_str(&fence.body) {
        Ok(value) => value,
        Err(error) => panic!("example {} is not TOML: {error}", fence.id),
    }
}

/// Checks the `[init]` table of one example and returns its match count.
fn check_init_table(fence: &Fence, init: &toml::map::Map<String, toml::Value>) -> usize {
    match check_init_example(fence, init) {
        Ok(found) => usize::from(found),
        Err(error) => panic!("example {}: {error}", fence.id),
    }
}

/// Checks the `[scaleway]` table of one example and returns its match count.
fn check_scaleway_table(fence: &Fence, scaleway: &toml::map::Map<String, toml::Value>) -> usize {
    match check_scaleway_example(fence, scaleway) {
        Ok(found) => usize::from(found),
        Err(error) => panic!("example {}: {error}", fence.id),
    }
}

#[test]
fn user_guide_toml_examples_match_the_configuration_types() {
    let mut toml_examples = 0;
    let examples = user_guide_examples().expect("the user guide examples should load");
    for fence in examples.iter().filter(|fence| fence.language == "toml") {
        toml_examples += 1;
        let value = parse_toml_fence(fence);
        if let Some(init) = value.get("init").and_then(toml::Value::as_table) {
            check_init_table(fence, init);
        }
        if let Some(scaleway) = value.get("scaleway").and_then(toml::Value::as_table) {
            check_scaleway_table(fence, scaleway);
        }
    }
    assert!(
        toml_examples >= 3,
        "expected the guide's TOML examples, found {toml_examples}"
    );

    // Root-level examples carry no table, so each is checked against the
    // production type that reads it, merged over that type's documented
    // defaults as the loader does.
    check_root_level_toml_examples(&examples).expect("the root-level examples should match");
}

#[test]
fn user_guide_shell_examples_are_syntactically_valid() {
    // The recovery example uses `<placeholder>` arguments, which are not
    // valid shell; `the_recovery_example_matches_the_error_message` ties it to
    // the command the implementation prints instead.
    let examples = user_guide_examples().expect("the user guide examples should load");
    for fence in examples
        .iter()
        .filter(|fence| matches!(fence.language.as_str(), "bash" | "sh"))
    {
        let status = match Command::new("bash")
            .arg("-n")
            .arg("-c")
            .arg(&fence.body)
            .status()
        {
            Ok(status) => status,
            Err(error) => panic!("running bash -n for {}: {error}", fence.id),
        };
        assert!(status.success(), "example {} is not valid shell", fence.id);
    }
}

#[test]
fn the_recovery_example_matches_the_error_message() {
    let fences = user_guide_examples().expect("the user guide examples should load");
    let recovery = fences
        .iter()
        .find(|fence| fence.id == "users-guide-detach-recovery")
        .expect("the recovery example should exist");
    assert!(
        recovery.body.contains("scw instance server detach-volume"),
        "{}",
        recovery.body
    );

    let error = ScalewayBackendError::VolumeDetachRetainsServer {
        volume_id: String::from("vol-1"),
        instance_id: String::from("srv-1"),
        zone: String::from("fr-par-1"),
        message: String::from("detach rejected"),
    };
    let rendered = error.to_string();
    // The documented command, with its placeholders filled in, must appear
    // verbatim in the error; a swapped or missing argument would not match.
    let joined = recovery.body.replace("\\\n", " ");
    let normalized = joined.split_whitespace().collect::<Vec<_>>().join(" ");
    let documented = normalized
        .replace("<instance>", "srv-1")
        .replace("<volume>", "vol-1")
        .replace("<zone>", "fr-par-1");
    assert!(
        rendered.contains(&documented),
        "documented command {documented:?} not found in {rendered}"
    );
}

/// Runs the published `mriya` commands through the real binary.
///
/// The environment has no Scaleway credentials and a missing configuration
/// path, so each command stops at configuration validation. That still proves
/// the documented options and subcommands are accepted by the parser, which a
/// syntax check alone cannot.
///
/// This case links the binary into a capability directory and builds a POSIX
/// `PATH`, so it is Unix-only. The remaining tests still load every fence and
/// check its syntax on any platform.
#[cfg(unix)]
#[test]
fn user_guide_mriya_examples_are_accepted_by_the_cli() {
    let binary = env!("CARGO_BIN_EXE_mriya");
    let temp = TempDir::new().expect("a temp dir should be available");
    let root = Utf8Path::from_path(temp.path()).expect("the temp path should be UTF-8");
    // A capability directory cannot link to a target outside its sandbox, so
    // the test creates the link through the host API.
    std::os::unix::fs::symlink(binary, temp.path().join("mriya"))
        .expect("the mriya binary should link into the temp dir");
    let path = format!("{root}:/usr/bin:/bin");
    let config = temp.path().join("missing-mriya.toml");

    let examples = user_guide_examples().expect("the user guide examples should load");
    for fence in examples
        .iter()
        .filter(|fence| fence.language == "bash" && fence.body.trim_start().starts_with("mriya "))
    {
        let output = match Command::new("bash")
            .arg("-c")
            .arg(&fence.body)
            .env_clear()
            .env("PATH", &path)
            .env("HOME", temp.path())
            .env("MRIYA_CONFIG_PATH", &config)
            .output()
        {
            Ok(output) => output,
            Err(error) => panic!("running example {}: {error}", fence.id),
        };
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_ne!(
            output.status.code(),
            Some(2),
            "example {} was rejected by the CLI: {stderr}",
            fence.id
        );
        for marker in [
            "unexpected argument",
            "unrecognized subcommand",
            "invalid value",
        ] {
            assert!(
                !stderr.contains(marker),
                "example {} was rejected by the CLI: {stderr}",
                fence.id
            );
        }
    }
}
