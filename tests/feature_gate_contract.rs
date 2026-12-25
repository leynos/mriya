//! Contract for the retired `test-backdoors` feature gate.
//!
//! The fake-run module is private to the binary crate, so an external compile
//! test cannot name it even when its guard is wrong: a trybuild case that
//! referenced `test_backdoors` would fail with or without `cfg(test)`, which
//! proves nothing. This contract therefore asserts the compile-time surface
//! itself — the manifest declares no such feature, every guard in the binary is
//! a test guard, and the fake dispatch sits behind one — and drives the compiler
//! through Cargo to prove that the retired feature is rejected outright.
//! `tests/cli_run.rs` supplies the behavioural half against the shipped binary.
//!
//! The retired feature name is assembled rather than spelled, so this file
//! cannot satisfy its own absence check.

use camino::Utf8Path;
use cap_std::{ambient_authority, fs_utf8::Dir};

/// The retired Cargo feature, never to return.
const RETIRED_FEATURE: &str = concat!("test", "-backdoors");

/// The binary module that implements the fake run modes.
const FAKE_RUN_MODULE: &str = concat!("test", "_backdoors");

/// The call that performs a fake outcome, identified by its opening paren so it
/// cannot match the import that names the same function.
const DISPATCH_CALL: &str = "select_fake_outcome(";

/// One repository file's text, read through a capability handle.
struct Source {
    /// Path of the file relative to the manifest directory.
    relative: String,
    /// The file's contents.
    text: String,
}

impl Source {
    /// Reads `relative` from the manifest directory.
    fn read(relative: &str) -> Result<Self, String> {
        let manifest = Utf8Path::new(env!("CARGO_MANIFEST_DIR"));
        let dir = Dir::open_ambient_dir(manifest, ambient_authority())
            .map_err(|error| format!("{manifest} should open: {error}"))?;
        let text = dir
            .read_to_string(relative)
            .map_err(|error| format!("{manifest}/{relative} should read: {error}"))?;
        Ok(Self {
            relative: relative.to_owned(),
            text,
        })
    }

    /// Wraps literal text for a unit test of a parser helper.
    #[cfg(test)]
    fn from_text(text: &str) -> Self {
        Self {
            relative: String::from("<test>"),
            text: text.to_owned(),
        }
    }

    /// Returns the file's path, for failure messages.
    fn relative(&self) -> &str { &self.relative }

    /// Returns the file's text.
    fn as_str(&self) -> &str { &self.text }
}

/// Fails unless `source` contains `needle`.
///
/// Every caller asserts a fact that must be present, so a renamed or moved
/// file cannot make the contract pass by finding nothing.
fn require_contains(source: &Source, needle: &str) -> Result<(), String> {
    if source.as_str().contains(needle) {
        Ok(())
    } else {
        Err(format!("{} is missing `{needle}`", source.relative()))
    }
}

#[test]
fn the_manifest_declares_no_retired_feature() -> Result<(), String> {
    let manifest = Source::read("Cargo.toml")?;

    if manifest.as_str().contains(RETIRED_FEATURE) {
        return Err(format!(
            "Cargo.toml names `{RETIRED_FEATURE}`; the fake run modes must compile only under \
             cfg(test), so no build flag may enable them"
        ));
    }
    require_contains(&manifest, "[package]")?;
    Ok(())
}

#[test]
fn the_fake_run_module_is_guarded_by_cfg_test_alone() -> Result<(), String> {
    let main = Source::read("src/main.rs")?;

    require_contains(&main, &format!("#[cfg(test)]\nmod {FAKE_RUN_MODULE};"))?;
    if main.as_str().contains(RETIRED_FEATURE) {
        return Err(format!(
            "src/main.rs names `{RETIRED_FEATURE}`; the guard must be `#[cfg(test)]` alone"
        ));
    }

    // The import and the dispatch may live in the command module that uses
    // them, so both files are checked for test-only guards.
    for relative in ["src/main.rs", "src/commands/run.rs"] {
        require_test_guards(&Source::read(relative)?)?;
    }
    Ok(())
}

/// Fails unless every cfg condition and fake-module use in `source` is test-only.
fn require_test_guards(source: &Source) -> Result<(), String> {
    require_only_test_conditions(source).map_err(|index| {
        let found = source
            .as_str()
            .lines()
            .nth(index)
            .map_or("", |line| line.trim_start());
        format!(
            "{}:{}: `{found}` is not a `cfg(test)` guard",
            source.relative(),
            index + 1
        )
    })?;
    if source.as_str().contains(&format!("{FAKE_RUN_MODULE}::")) && !import_is_test_guarded(source)
    {
        return Err(format!(
            "{}: `{FAKE_RUN_MODULE}::` is not attached to a `cfg(test)` item",
            source.relative()
        ));
    }
    Ok(())
}

/// Returns the line index of any non-test `cfg` condition, if there is one.
fn require_only_test_conditions(source: &Source) -> Result<(), usize> {
    source
        .as_str()
        .lines()
        .enumerate()
        .find_map(|(index, line)| {
            let trimmed = line.trim_start();
            let is_condition = trimmed.starts_with("#[cfg(") || trimmed.starts_with("#[cfg_attr(");
            (is_condition && trimmed != "#[cfg(test)]").then_some(index)
        })
        .map_or(Ok(()), Err)
}

/// Reports whether every fake-module import is attached to `#[cfg(test)]`.
fn import_is_test_guarded(source: &Source) -> bool {
    let lines: Vec<&str> = source.as_str().lines().collect();
    guarded_use_indices(&lines).is_some_and(|indices| {
        indices
            .into_iter()
            .all(|index| use_line_is_test_guarded(&lines, index))
    })
}

/// Returns the line indices that mention the fake module, if any do.
fn guarded_use_indices(lines: &[&str]) -> Option<Vec<usize>> {
    let marker = format!("{FAKE_RUN_MODULE}::");
    let indices = lines
        .iter()
        .enumerate()
        .filter(|(_, line)| line.contains(&marker))
        .map(|(index, _)| index)
        .collect::<Vec<_>>();
    if indices.is_empty() {
        None
    } else {
        Some(indices)
    }
}

/// Reports whether the use statement starting at `index` has a test guard.
fn use_line_is_test_guarded(lines: &[&str], index: usize) -> bool {
    let Some(start) = enclosing_use_start(lines, index) else {
        return false;
    };
    guard_above(lines, start) == Some("#[cfg(test)]")
}

/// Finds the start of the `use` statement a reference at `index` belongs to.
///
/// Walking upwards is bounded by the previous item declaration, so a reference
/// inside a function body is reported as unguarded rather than borrowed from an
/// unrelated `use` further up the file.
fn enclosing_use_start(lines: &[&str], index: usize) -> Option<usize> {
    (0..=index)
        .rev()
        .find(|&start| {
            let trimmed = lines.get(start).map_or("", |line| line.trim_start());
            trimmed.starts_with("use ") || is_item_declaration(trimmed)
        })
        .filter(|&start| {
            lines
                .get(start)
                .is_some_and(|line| line.trim_start().starts_with("use "))
        })
}

/// Returns the trimmed attribute line immediately above `index`.
fn guard_above<'a>(lines: &[&'a str], index: usize) -> Option<&'a str> {
    index
        .checked_sub(1)
        .and_then(|guard_index| lines.get(guard_index))
        .map(|guard_line| guard_line.trim())
}

/// Reports whether a trimmed line begins an item other than a `use`.
///
/// Visibility and item qualifiers are removed first, so `async fn`,
/// `const fn`, `unsafe fn`, `extern "C" fn` and `pub(crate) fn` all count as
/// boundaries. A reference inside such a function must therefore find its own
/// guard rather than borrowing one from an earlier `use`.
fn is_item_declaration(trimmed: &str) -> bool {
    let mut text = trimmed;
    if let Some(rest) = text.strip_prefix("pub(") {
        let Some((_, tail)) = rest.split_once(')') else {
            return false;
        };
        text = tail.trim_start();
    } else if let Some(rest) = text.strip_prefix("pub ") {
        text = rest.trim_start();
    }
    while let Some((qualifier, rest)) = text.split_once(' ') {
        if !matches!(
            qualifier,
            "async" | "const" | "unsafe" | "extern" | "default"
        ) {
            break;
        }
        text = rest.trim_start();
    }
    [
        "fn ", "impl ", "mod ", "trait ", "struct ", "enum ", "type ", "static ",
    ]
    .iter()
    .any(|prefix| text.starts_with(prefix))
}

#[test]
fn a_guarded_import_is_accepted() {
    assert!(import_is_test_guarded(&Source::from_text(
        "#[cfg(test)]\nuse crate::test_backdoors::run;\n"
    )));
}

#[test]
fn a_guarded_import_followed_by_a_function_reference_is_rejected() {
    assert!(!import_is_test_guarded(&Source::from_text(concat!(
        "#[cfg(test)]\n",
        "use crate::test_backdoors::run;\n",
        "fn helper() { test_backdoors::run(); }\n"
    ))));
}

#[test]
fn a_guarded_import_followed_by_an_async_function_reference_is_rejected() {
    assert!(!import_is_test_guarded(&Source::from_text(concat!(
        "#[cfg(test)]\n",
        "use crate::test_backdoors::run;\n",
        "async fn helper() { test_backdoors::run(); }\n"
    ))));
}

/// Returns the source of the run composition root `exec_run` alone.
///
/// Scoping the guard search to the function is what stops an unrelated test
/// guard elsewhere in the file from satisfying the check. The slice runs from
/// the item to the next closing brace in column zero, which `cargo fmt` fixes.
fn run_command_body(source: &Source) -> Result<&str, String> {
    let start = source
        .as_str()
        .find("async fn exec_run(")
        .ok_or_else(|| String::from("the run entry point is missing"))?;
    let item = source
        .as_str()
        .get(start..)
        .ok_or_else(|| format!("the run entry point at byte {start} is not addressable"))?;
    let end = item
        .find("\n}\n")
        .ok_or_else(|| String::from("the run entry point has no closing brace in column zero"))?;
    item.get(..end)
        .ok_or_else(|| format!("the run entry point body at byte {end} is not addressable"))
}

#[test]
fn the_fake_dispatch_sits_behind_a_test_guard() -> Result<(), String> {
    // The run composition root lives in its command module; the binary root
    // keeps the module guard.
    let source = Source::read("src/commands/run.rs")?;
    let body = run_command_body(&source)?;

    let sites = body.matches(DISPATCH_CALL).count();
    if sites != 1 {
        return Err(format!(
            "expected exactly one fake dispatch call in exec_run, found {sites}"
        ));
    }
    let guards = body.matches("#[cfg(").count();
    if guards != 1 {
        return Err(format!(
            "expected exactly one cfg guard in exec_run, found {guards}"
        ));
    }
    let guard_at = body
        .find("#[cfg(test)]")
        .ok_or_else(|| String::from("exec_run has no `#[cfg(test)]` guard"))?;
    let dispatch_at = body
        .find(DISPATCH_CALL)
        .ok_or_else(|| format!("the fake dispatch call `{DISPATCH_CALL}` is missing"))?;
    if dispatch_at < guard_at {
        return Err(String::from(
            "the fake dispatch runs before the test guard, so it is unguarded",
        ));
    }
    let between = body
        .get(guard_at..dispatch_at)
        .ok_or_else(|| String::from("the guarded region is not addressable"))?;
    if between.contains('}') {
        return Err(String::from(
            "the test guard's block closes before the fake dispatch, so the dispatch is unguarded",
        ));
    }
    if !between
        .trim_start_matches("#[cfg(test)]")
        .trim_start()
        .starts_with('{')
    {
        return Err(String::from(
            "the test guard does not open the block containing the fake dispatch",
        ));
    }
    Ok(())
}

/// Cargo must reject the retired feature, so no build flag can enable the fake
/// run modes.
///
/// This is the executable compile-time check: the source checks above could all
/// hold while a feature of this name was quietly reintroduced, and a trybuild
/// case cannot reach the module because it is private to the binary crate. The
/// build fails during resolution, before any compilation, so it needs no warm-up
/// and no network.
#[test]
fn cargo_rejects_the_retired_feature() -> Result<(), String> {
    let requested = format!("--features={RETIRED_FEATURE}");
    let output = std::process::Command::new(env!("CARGO"))
        .current_dir(Utf8Path::new(env!("CARGO_MANIFEST_DIR")))
        .env("CARGO_NET_OFFLINE", "true")
        .args(["build", "--bin", "mriya", requested.as_str()])
        .output()
        .map_err(|error| format!("cargo should start: {error}"))?;

    if output.status.success() {
        return Err(format!(
            "cargo accepted `{RETIRED_FEATURE}`; the feature must not return"
        ));
    }
    let stderr = String::from_utf8_lossy(&output.stderr);
    let expected = format!("does not contain this feature: {RETIRED_FEATURE}");
    if stderr.contains(&expected) {
        Ok(())
    } else {
        Err(format!(
            "cargo failed without naming the retired feature; stderr: {stderr}"
        ))
    }
}
