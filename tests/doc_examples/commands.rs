//! Exercises the published command examples against the built binaries.
//!
//! Each example is loaded from the shipped user guide, split into its argument
//! vector, and run in the same isolated environment the binary suites use. A
//! fail-closed argument or a fake provider tool keeps the invocation offline.

use std::process::Command as ProcessCommand;

use anyhow::{Context as _, bail, ensure};
use tempfile::TempDir;

use super::{Example, example};

/// The argument that stops an isolated invocation before provisioning.
const FAIL_CLOSED_ARGUMENT: &str = "fail\tclosed";

/// Splits a shell command body into words, handling line continuations.
///
/// The documented examples use only plain words and `\`-newline continuations.
fn shell_words(body: &str) -> anyhow::Result<Vec<String>> {
    let mut words = Vec::new();
    let mut current = String::new();
    let mut characters = body.chars().peekable();
    while let Some(character) = characters.next() {
        if character == '\\' {
            push_continuation(&mut characters, &mut current)?;
        } else if matches!(character, '\'' | '"') {
            bail!("example contains a quoted word the loader does not parse");
        } else if character.is_whitespace() {
            flush_word(&mut words, &mut current);
        } else {
            current.push(character);
        }
    }
    flush_word(&mut words, &mut current);
    Ok(words)
}

/// Consumes a backslash escape, keeping a continued newline out of the word.
fn push_continuation(
    characters: &mut std::iter::Peekable<std::str::Chars<'_>>,
    current: &mut String,
) -> anyhow::Result<()> {
    match characters.next() {
        Some('\n') => Ok(()),
        Some('\r') if characters.peek() == Some(&'\n') => {
            characters.next();
            Ok(())
        }
        Some(other) => {
            current.push(other);
            Ok(())
        }
        None => bail!("example ends with a trailing backslash"),
    }
}

/// Moves a completed word into `words`, when one is pending.
fn flush_word(words: &mut Vec<String>, current: &mut String) {
    if !current.is_empty() {
        words.push(std::mem::take(current));
    }
}

/// Loads one marked bash example and returns its command words.
fn bash_words<'a>(
    examples: &'a [Example],
    identifier: &str,
) -> anyhow::Result<(Vec<String>, &'a Example)> {
    let loaded = example(examples, identifier)?;
    ensure!(
        loaded.language == "bash",
        "{identifier} should be a bash example, got {:?}",
        loaded.language
    );
    let words = shell_words(&loaded.body)
        .with_context(|| format!("{identifier} should split into a command line"))?;
    Ok((words, loaded))
}

/// Replaces the destination after `--manifest`, before the `--` separator.
fn replace_manifest(words: &mut [String], destination: &str) -> anyhow::Result<()> {
    let separator = words
        .iter()
        .position(|word| word == "--")
        .unwrap_or(words.len());
    let index = words
        .iter()
        .take(separator)
        .position(|word| word == "--manifest")
        .context("the example should pass --manifest before the command separator")?;
    let value = words
        .get_mut(index + 1)
        .context("--manifest should have a value")?;
    *value = destination.to_owned();
    Ok(())
}

/// Returns the path of a fresh manifest inside a temporary directory.
fn manifest_path() -> anyhow::Result<(TempDir, String)> {
    let directory = TempDir::new().context("a temporary directory")?;
    let path = directory.path().join("manifest.json");
    let text = path
        .to_str()
        .context("the temporary manifest path should be UTF-8")?
        .to_owned();
    Ok((directory, text))
}

/// Runs one `mriya` subcommand in the isolated environment.
fn run_mriya(
    subcommand: &str,
    args: &[String],
) -> anyhow::Result<crate::isolated_binary::CliOutput> {
    let (mut command, _isolation) = crate::isolated_binary::base_command(subcommand)
        .context("the isolated mriya command should be created")?;
    command.args(args);
    let output = command
        .output()
        .context("the isolated mriya command should run")?;
    Ok(crate::isolated_binary::CliOutput::from_process_output(
        output,
    ))
}

/// Reads a manifest written by the binary through a capability handle.
fn read_manifest(path: &str) -> anyhow::Result<mriya::RunManifest> {
    let manifest_path = camino::Utf8Path::new(path);
    let parent = manifest_path
        .parent()
        .context("the manifest has a parent")?;
    let name = manifest_path
        .file_name()
        .context("the manifest has a file name")?;
    let text = cap_std::fs_utf8::Dir::open_ambient_dir(parent, cap_std::ambient_authority())
        .context("the manifest directory should open")?
        .read_to_string(name)
        .context("the manifest should be written")?;
    serde_json::from_str(&text).context("the manifest should parse as its schema")
}

/// One published `mriya` example that stops before provisioning.
struct ManifestExample {
    /// Tested-example identifier.
    identifier: &'static str,
    /// Subcommand the example selects.
    subcommand: &'static str,
    /// Manifest mode the partial record must carry.
    mode: mriya::ManifestMode,
    /// Whether the example must declare both arm flags.
    needs_arm_flags: bool,
}

/// Runs a documented manifest example offline and checks its failure record.
fn check_manifest_example(examples: &[Example], spec: &ManifestExample) -> anyhow::Result<()> {
    let (mut words, _example) = bash_words(examples, spec.identifier)?;
    ensure!(
        words.first().map(String::as_str) == Some("mriya")
            && words.get(1).map(String::as_str) == Some(spec.subcommand),
        "{} should invoke mriya {}, got {words:?}",
        spec.identifier,
        spec.subcommand
    );
    if spec.needs_arm_flags {
        ensure!(
            words.iter().any(|word| word == "--ref") && words.iter().any(|word| word == "--source"),
            "{} should declare a ref arm and a source arm: {words:?}",
            spec.identifier
        );
    }
    let (_manifest_dir, manifest_text) = manifest_path()?;
    replace_manifest(&mut words, &manifest_text)?;
    let mut invocation = words
        .get(2..)
        .context("the example should pass arguments after the subcommand")?
        .to_vec();
    invocation.push(String::from(FAIL_CLOSED_ARGUMENT));

    let captured = run_mriya(spec.subcommand, &invocation)?;

    ensure!(
        captured.status_code == 1,
        "{} should stop at validation, got status {}: {}",
        spec.identifier,
        captured.status_code,
        captured.stderr
    );
    ensure!(
        captured.stdout.is_empty(),
        "{} should print nothing to stdout: {}",
        spec.identifier,
        captured.stdout
    );
    ensure!(
        captured.stderr.contains("control characters"),
        "{} should hit the fail-closed argument: {}",
        spec.identifier,
        captured.stderr
    );
    let manifest = read_manifest(&manifest_text)?;
    ensure!(
        manifest.mode == spec.mode,
        "{} should record the expected mode, got {:?}",
        spec.identifier,
        manifest.mode
    );
    ensure!(
        manifest.outcome.status == mriya::RunStatus::Failed,
        "{} should record a failed outcome, got {:?}",
        spec.identifier,
        manifest.outcome
    );
    Ok(())
}

/// The published manifest examples and what each must record.
const MANIFEST_EXAMPLES: [ManifestExample; 2] = [
    ManifestExample {
        identifier: "run-manifest",
        subcommand: "run",
        mode: mriya::ManifestMode::Run,
        needs_arm_flags: false,
    },
    ManifestExample {
        identifier: "compare-five-pairs",
        subcommand: "compare",
        mode: mriya::ManifestMode::Compare,
        needs_arm_flags: true,
    },
];

/// Runs both documented manifest examples offline.
pub(super) fn check_manifest_examples(examples: &[Example]) -> anyhow::Result<()> {
    for spec in &MANIFEST_EXAMPLES {
        check_manifest_example(examples, spec)?;
    }
    Ok(())
}

/// Writes a fake `scw` script that reports no expired resources.
#[cfg(unix)]
fn fake_scw(directory: &camino::Utf8Path) -> anyhow::Result<camino::Utf8PathBuf> {
    use std::io::Write as _;

    use cap_std::fs::PermissionsExt as _;

    let log = directory.join("scw-calls.log");
    let script_path = directory.join("scw");
    let script = format!(
        concat!(
            "#!/bin/sh\n",
            "printf '%s\\n' \"$*\" >> '{}'\n",
            "case \"$1 $2 $3\" in\n",
            "  \"instance server list\") printf '%s\\n' '{{\"servers\":[],\"total_count\":0}}' ;;\n",
            "  \"instance volume list\") printf '%s\\n' '{{\"volumes\":[],\"total_count\":0}}' ;;\n",
            "  \"block volume list\") printf '%s\\n' '{{\"volumes\":[],\"total_count\":0}}' ;;\n",
            "  *) printf '%s\\n' '[]' ;;\n",
            "esac\n"
        ),
        log
    );
    let handle = cap_std::fs_utf8::Dir::open_ambient_dir(directory, cap_std::ambient_authority())
        .context("the fixture directory should open")?;
    let mut script_file = handle
        .create("scw")
        .context("the fake scw script should be created")?;
    script_file
        .write_all(script.as_bytes())
        .context("the fake scw script should be written")?;
    handle
        .set_permissions("scw", cap_std::fs::Permissions::from_mode(0o755))
        .context("the fake scw script should be executable")?;
    Ok(script_path)
}

/// Runs the documented `mriya-janitor --expired --dry-run` example against a
/// fake `scw` tool that reports no expired resources.
#[cfg(unix)]
pub(super) fn check_janitor_expired_example(examples: &[Example]) -> anyhow::Result<()> {
    let (words, _example) = bash_words(examples, "janitor-expired")?;
    ensure!(
        words.first().map(String::as_str) == Some("mriya-janitor"),
        "janitor-expired should invoke mriya-janitor, got {words:?}"
    );
    ensure!(
        words.iter().any(|word| word == "--expired")
            && words.iter().any(|word| word == "--dry-run"),
        "janitor-expired should request an expired dry run, got {words:?}"
    );
    let directory = TempDir::new().context("a temporary directory")?;
    let directory_path = camino::Utf8Path::from_path(directory.path())
        .context("the temporary directory should be UTF-8")?;
    let script = fake_scw(directory_path)?;
    let arguments = words
        .get(1..)
        .context("the example should pass arguments after the program name")?;

    let output = ProcessCommand::new(env!("CARGO_BIN_EXE_mriya-janitor"))
        .env_clear()
        .current_dir(directory.path())
        .args(arguments)
        .args(["--project-id", "project", "--scw-bin", script.as_str()])
        .output()
        .context("the janitor binary should run")?;

    ensure!(
        output.status.success(),
        "janitor-expired should succeed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    ensure!(
        stdout.contains("dry_run=true") && stdout.contains("matched_servers=0"),
        "janitor-expired should report an empty dry run: {stdout}"
    );
    let calls =
        cap_std::fs_utf8::Dir::open_ambient_dir(directory_path, cap_std::ambient_authority())
            .context("the fixture directory should open")?
            .read_to_string("scw-calls.log")
            .context("the fake scw should have been called")?;
    ensure!(
        calls.contains("instance server list"),
        "the dry run should list servers: {calls}"
    );
    ensure!(
        !calls.contains("delete") && !calls.contains("detach-volume") && !calls.contains(" stop "),
        "a dry run must not mutate resources: {calls}"
    );
    Ok(())
}

/// Confirms the janitor example selects a dry run without needing a provider.
#[cfg(not(unix))]
pub(super) fn check_janitor_expired_example(examples: &[Example]) -> anyhow::Result<()> {
    let (words, _example) = bash_words(examples, "janitor-expired")?;
    ensure!(
        words.first().map(String::as_str) == Some("mriya-janitor"),
        "janitor-expired should invoke mriya-janitor, got {words:?}"
    );
    ensure!(
        words.iter().any(|word| word == "--expired")
            && words.iter().any(|word| word == "--dry-run"),
        "janitor-expired should request an expired dry run, got {words:?}"
    );
    Ok(())
}
