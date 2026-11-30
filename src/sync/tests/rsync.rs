//! Tests for rsync argument construction and sync behaviour.

use camino::Utf8Path;
use rstest::rstest;
use tempfile::TempDir;

use super::{
    super::{syncer::RsyncFilter, *},
    fixtures::{base_config, networking},
};
use crate::test_support::ScriptedRunner;

#[rstest]
fn build_rsync_args_remote_includes_gitignore_filter(base_config: SyncConfig) {
    let runner = ScriptedRunner::new();
    let syncer = Syncer::new(base_config, runner).expect("config should validate");
    let destination = SyncDestination::Remote {
        user: String::from("ubuntu"),
        host: String::from("1.2.3.4"),
        port: 2222,
        path: Utf8PathBuf::from("/remote"),
    };
    let source_dir = TempDir::new().expect("temp dir");
    let source = Utf8PathBuf::from_path_buf(source_dir.path().to_path_buf()).expect("utf8 path");
    let args = syncer
        .build_rsync_args(&source, &destination, RsyncFilter::GitIgnore)
        .expect("args should build");

    let args_strs: Vec<String> = args
        .iter()
        .map(|a| a.to_string_lossy().into_owned())
        .collect();
    assert!(args_strs.contains(&String::from("--filter=:- .gitignore")));
    assert!(args_strs.contains(&String::from("--exclude")));
    assert!(args_strs.contains(&String::from(".git/")));
    assert!(
        args_strs.iter().any(|arg| arg.starts_with("--rsh")),
        "expected --rsh wrapper"
    );
    assert!(
        args_strs.iter().any(|arg| arg.contains("ssh -p 2222")),
        "expected ssh port in remote shell: {args_strs:?}"
    );
}

#[rstest]
fn build_rsync_args_local_omits_remote_shell(base_config: SyncConfig) {
    let runner = ScriptedRunner::new();
    let syncer = Syncer::new(base_config, runner).expect("config should validate");
    let destination = SyncDestination::Local {
        path: Utf8PathBuf::from("/tmp/dst"),
    };
    let source_dir = TempDir::new().expect("temp dir");
    let source = Utf8PathBuf::from_path_buf(source_dir.path().to_path_buf()).expect("utf8 path");
    let args = syncer
        .build_rsync_args(&source, &destination, RsyncFilter::GitIgnore)
        .expect("args should build");
    let args_strs: Vec<String> = args
        .iter()
        .map(|a| a.to_string_lossy().into_owned())
        .collect();
    assert!(
        !args_strs.iter().any(|arg| arg.starts_with("--rsh")),
        "local sync should not set --rsh"
    );
    assert_eq!(args_strs.last().map(String::as_str), Some("/tmp/dst"));
}

#[rstest]
fn sync_returns_error_on_non_zero_rsync_status(base_config: SyncConfig) {
    let runner = ScriptedRunner::new();
    runner.push_failure(12);
    let syncer = Syncer::new(base_config, runner).expect("config should validate");
    let destination = SyncDestination::Local {
        path: Utf8PathBuf::from("/tmp/dst"),
    };
    let err = syncer
        .sync(Utf8Path::new("/"), &destination)
        .expect_err("non-zero rsync should error");
    let SyncError::CommandFailure {
        status,
        status_text,
        ..
    } = err
    else {
        panic!("expected CommandFailure");
    };
    assert_eq!(status, Some(12));
    assert_eq!(status_text, "12");
}

#[rstest]
fn sync_succeeds_on_zero_status(base_config: SyncConfig) {
    let runner = ScriptedRunner::new();
    runner.push_success();
    let syncer = Syncer::new(base_config, runner).expect("config should validate");
    let destination = SyncDestination::Local {
        path: Utf8PathBuf::from("/tmp/dst"),
    };
    assert!(syncer.sync(Utf8Path::new("/"), &destination).is_ok());
}

#[rstest]
fn exact_sync_drops_the_gitignore_filter(base_config: SyncConfig) {
    let runner = ScriptedRunner::new();
    let syncer = Syncer::new(base_config, runner).expect("config should validate");
    let destination = SyncDestination::Local {
        path: Utf8PathBuf::from("/tmp/dst"),
    };
    let source_dir = TempDir::new().expect("temp dir");
    let source = Utf8PathBuf::from_path_buf(source_dir.path().to_path_buf()).expect("utf8 path");
    let args = syncer
        .build_rsync_args(&source, &destination, RsyncFilter::Exact)
        .expect("args should build");
    let args_strs: Vec<String> = args
        .iter()
        .map(|arg| arg.to_string_lossy().into_owned())
        .collect();

    assert!(
        !args_strs.iter().any(|arg| arg.contains("--filter")),
        "the staged tree must not be filtered again"
    );
    assert!(args_strs.iter().any(|arg| arg == "--delete"));
    assert!(args_strs.iter().any(|arg| arg == "--checksum"));
    assert!(args_strs.iter().any(|arg| arg == ".git/"));
}

#[test]
fn a_declared_lifetime_wraps_remote_commands() {
    use std::time::{Duration, Instant};

    let runner = ScriptedRunner::new();
    runner.push_success();
    let syncer = Syncer::new(base_config(), runner.clone())
        .expect("config should validate")
        .with_command_deadline(Instant::now() + Duration::from_secs(30));

    syncer
        .run_remote(&networking(), "echo ok")
        .expect("the remote command should run");

    let invocation = runner
        .invocations()
        .into_iter()
        .next()
        .expect("the ssh invocation");
    let payload = invocation
        .args
        .last()
        .map(|arg| arg.to_string_lossy().into_owned())
        .expect("the remote payload");
    assert!(
        payload.starts_with("now=$(date +%s); remaining=$(("),
        "a lifetime must bound the invocation: {payload}"
    );
    assert!(
        payload.contains("timeout --signal=TERM --kill-after=5s"),
        "{payload}"
    );
    assert!(payload.contains("${SHELL:-/bin/sh}"), "{payload}");
    assert!(payload.contains("echo ok"), "{payload}");
}

#[rstest]
fn remote_exact_sync_creates_the_destination_path(base_config: SyncConfig) {
    let runner = ScriptedRunner::new();
    let syncer = Syncer::new(base_config, runner).expect("config should validate");
    let destination = SyncDestination::Remote {
        user: String::from("ubuntu"),
        host: String::from("1.2.3.4"),
        port: 22,
        path: Utf8PathBuf::from("/remote/path/arm"),
    };
    let source_dir = TempDir::new().expect("temp dir");
    let source = Utf8PathBuf::from_path_buf(source_dir.path().to_path_buf()).expect("utf8 path");

    let args = syncer
        .build_rsync_args(&source, &destination, RsyncFilter::Exact)
        .expect("args should build");
    let args_strs: Vec<String> = args
        .iter()
        .map(|arg| arg.to_string_lossy().into_owned())
        .collect();

    assert!(
        args_strs.iter().any(|arg| arg == "--mkpath"),
        "{args_strs:?}"
    );
    assert!(args_strs.iter().any(|arg| arg == "--checksum"));
}

#[test]
fn a_source_environment_is_exported_before_the_directory_change() {
    use crate::provenance::SourceEnvironment;

    let runner = ScriptedRunner::new();
    runner.push_success();
    let syncer = Syncer::new(base_config(), runner.clone())
        .expect("config should validate")
        .with_source_environment(SourceEnvironment {
            commit: Some(String::from("abc123")),
            dirty: Some(true),
            tree_digest: String::from("sha256:00"),
        });

    syncer
        .run_remote(&networking(), "echo ok")
        .expect("the remote command should run");

    let invocation = runner
        .invocations()
        .into_iter()
        .next()
        .expect("the ssh invocation");
    let payload = invocation
        .args
        .last()
        .map(|arg| arg.to_string_lossy().into_owned())
        .expect("the remote payload");
    for expected in [
        "MRIYA_SOURCE_COMMIT=abc123",
        "MRIYA_SOURCE_DIRTY=true",
        "MRIYA_SOURCE_DIGEST='sha256:00'",
    ] {
        assert!(payload.contains(expected), "missing {expected}: {payload}");
    }
    assert!(
        payload.find("MRIYA_SOURCE_DIGEST").unwrap_or(usize::MAX)
            < payload.find("cd ").unwrap_or(usize::MAX),
        "exports must precede the directory change: {payload}"
    );
}
