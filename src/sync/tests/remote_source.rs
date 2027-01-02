//! Tests that remote commands export the staged source identity.

use rstest::rstest;

use super::fixtures::{base_config, networking};
use crate::{
    provenance::{GitIdentity, SourceEnvironment, SourceIdentity, SourceInput},
    sync::{SyncConfig, Syncer},
    test_support::ScriptedRunner,
};

/// Builds a staged identity with known source facts.
fn source_identity(commit: &str, digest: &str, dirty: bool) -> SourceIdentity {
    SourceIdentity {
        arm: None,
        input: SourceInput::WorkingTree {
            path: String::from("/workspace"),
        },
        commit: Some(commit.to_owned()),
        tree_digest: digest.to_owned(),
        file_count: 3,
        total_bytes: 12,
        pinned_inputs: Vec::new(),
        git: Some(GitIdentity {
            commit: commit.to_owned(),
            dirty,
            dirty_paths: Vec::new(),
            dirty_count: 0,
            repository_root: String::from("."),
        }),
        git_unavailable_reason: None,
    }
}

#[rstest]
fn run_remote_exports_the_staged_source_facts(base_config: SyncConfig) {
    let runner = ScriptedRunner::new();
    runner.push_success();
    let environment =
        SourceEnvironment::from_identity(&source_identity("abc123", "sha256:deadbeef", true));
    let syncer = Syncer::new(base_config, runner.clone())
        .expect("config should validate")
        .with_source_environment(environment);

    syncer
        .run_remote(&networking(), "cargo test")
        .expect("run_remote should succeed");

    let invocation = runner.invocations().into_iter().next().expect("one call");
    let command = invocation.command_string();
    for expected in [
        "export MRIYA_SOURCE_COMMIT=abc123;",
        "export MRIYA_SOURCE_DIRTY=true;",
        "export MRIYA_SOURCE_DIGEST='sha256:deadbeef';",
    ] {
        assert!(command.contains(expected), "missing {expected}: {command}");
    }
}

#[rstest]
fn run_remote_omits_source_facts_without_a_staged_environment(base_config: SyncConfig) {
    let runner = ScriptedRunner::new();
    runner.push_success();
    let syncer = Syncer::new(base_config, runner.clone()).expect("config should validate");

    syncer
        .run_remote(&networking(), "cargo test")
        .expect("run_remote should succeed");

    let invocation = runner.invocations().into_iter().next().expect("one call");
    let command = invocation.command_string();
    for variable in [
        "MRIYA_SOURCE_COMMIT=",
        "MRIYA_SOURCE_DIRTY=",
        "MRIYA_SOURCE_DIGEST=",
    ] {
        assert!(
            !command.contains(variable),
            "unexpected {variable}: {command}"
        );
    }
}
