//! Structural contract for the command workflows' dependency seams.
//!
//! The composition roots may name the production clock, run-ID source and
//! environment, but the preparation and dispatch functions they call must not.
//! These checks keep the seam tests meaningful: a regression that reintroduces
//! an ambient read fails here before a test can hide it.

use camino::Utf8Path;
use cap_std::{ambient_authority, fs_utf8::Dir};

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

    /// Returns the file's path, for failure messages.
    fn relative(&self) -> &str { &self.relative }

    /// Returns the file's text.
    fn as_str(&self) -> &str { &self.text }
}

/// Returns the body of the item starting at `needle`.
fn item_body<'a>(source: &'a Source, needle: &str) -> Result<&'a str, String> {
    let start = source
        .as_str()
        .find(needle)
        .ok_or_else(|| format!("{} is missing `{needle}`", source.relative()))?;
    let item = source
        .as_str()
        .get(start..)
        .ok_or_else(|| format!("{} at byte {start} is not addressable", source.relative()))?;
    let end = item.find("\n}\n").ok_or_else(|| {
        format!(
            "{}: `{needle}` has no closing brace in column zero",
            source.relative()
        )
    })?;
    item.get(..end)
        .ok_or_else(|| format!("{}: `{needle}` body is not addressable", source.relative()))
}

/// The command workflows must read their ambient dependencies through seams.
/// Reports the first ambient dependency `body` names, if any.
fn ambient_read(body: &str) -> Option<&'static str> {
    [
        "SYSTEM_CLOCK",
        "SYSTEM_RUN_IDS",
        "DefaultEnv",
        "load_without_cli_args",
    ]
    .into_iter()
    .find(|forbidden| body.contains(forbidden))
}

/// Fails when any workflow function reads an ambient dependency.
fn check_workflow(
    relative: &str,
    functions: &[&str],
    ambient: impl Fn(&str) -> Option<&'static str>,
) -> Result<(), String> {
    let source = Source::read(relative)?;
    for needle in functions {
        let body = item_body(&source, needle)?;
        if let Some(forbidden) = ambient(body) {
            return Err(format!(
                "{relative}: `{needle}` reads ambient `{forbidden}`; supply it through CliSeams"
            ));
        }
    }
    Ok(())
}

#[test]
fn command_workflows_read_no_ambient_clock_or_run_ids() -> Result<(), String> {
    check_workflow(
        "src/commands/run.rs",
        &["fn prepare_run(", "async fn dispatch_run("],
        ambient_read,
    )?;
    check_workflow(
        "src/commands/compare.rs",
        &["fn prepare_compare(", "async fn dispatch_compare("],
        ambient_read,
    )
}

/// The composition roots must not carry a process-wide mutable hook.
#[test]
fn no_run_hook_static_remains() -> Result<(), String> {
    for relative in ["src/main.rs", "src/commands/run.rs"] {
        let source = Source::read(relative)?;
        if source.as_str().contains("RUN_COMMAND_HOOK") {
            return Err(format!(
                "{relative} still references RUN_COMMAND_HOOK; pass a dependency to exec_run instead"
            ));
        }
    }
    Ok(())
}
