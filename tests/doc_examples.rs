//! Loads the marked examples from the user guide and exercises them.
//!
//! The parser lives in `doc_example_support/loader.rs` and the configuration
//! checks in `doc_example_support/checks.rs`; this suite owns the scenarios.

use std::process::Command;

use camino::Utf8Path;
use mriya::ScalewayBackendError;
use tempfile::TempDir;

#[path = "doc_example_support/checks.rs"]
mod checks;
#[path = "doc_example_support/loader.rs"]
mod loader;

use checks::{check_init_example, check_scaleway_example};
use loader::user_guide_examples;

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

#[test]
fn user_guide_toml_examples_match_the_configuration_types() {
    let mut checked = 0;
    let examples = user_guide_examples().expect("the user guide examples should load");
    for fence in examples.iter().filter(|fence| fence.language == "toml") {
        let value: toml::Value = toml::from_str(&fence.body)
            .unwrap_or_else(|error| panic!("example {} is not TOML: {error}", fence.id));
        if let Some(init) = value.get("init").and_then(toml::Value::as_table) {
            let found = check_init_example(fence, init).unwrap_or_else(|error| panic!("{error}"));
            checked += usize::from(found);
        }
        if let Some(scaleway) = value.get("scaleway").and_then(toml::Value::as_table) {
            let found =
                check_scaleway_example(fence, scaleway).unwrap_or_else(|error| panic!("{error}"));
            checked += usize::from(found);
        }
    }
    assert!(
        checked >= 3,
        "expected the guide's TOML examples, found {checked}"
    );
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
        let status = Command::new("bash")
            .arg("-n")
            .arg("-c")
            .arg(&fence.body)
            .status()
            .unwrap_or_else(|error| panic!("running bash -n for {}: {error}", fence.id));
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
        let output = Command::new("bash")
            .arg("-c")
            .arg(&fence.body)
            .env_clear()
            .env("PATH", &path)
            .env("HOME", temp.path())
            .env("MRIYA_CONFIG_PATH", &config)
            .output()
            .unwrap_or_else(|error| panic!("running example {}: {error}", fence.id));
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
