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
    let rsh = args_strs
        .windows(2)
        .find(|pair| pair.first().is_some_and(|arg| arg == "--rsh"))
        .and_then(|pair| pair.get(1));
    assert!(
        rsh.is_some_and(|value| {
            value.contains("'ssh'") && value.contains("'-p'") && value.contains("'2222'")
        }),
        "expected the rsync-quoted ssh command with its port: {args_strs:?}"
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
#[case::local(false)]
#[case::remote(true)]
fn exact_sync_drops_the_gitignore_filter(#[case] remote: bool) {
    let runner = ScriptedRunner::new();
    let syncer = Syncer::new(base_config(), runner).expect("config should validate");
    let destination = if remote {
        SyncDestination::Remote {
            user: String::from("ubuntu"),
            host: String::from("1.2.3.4"),
            port: 22,
            path: Utf8PathBuf::from("/remote/path/arm"),
        }
    } else {
        SyncDestination::Local {
            path: Utf8PathBuf::from("/tmp/dst"),
        }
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
        "the staged tree must not be filtered again: {args_strs:?}"
    );
    assert!(args_strs.iter().any(|arg| arg == "--delete"));
    assert!(args_strs.iter().any(|arg| arg == "--checksum"));
    assert!(args_strs.iter().any(|arg| arg == ".git/"));
    assert!(
        !args_strs.iter().any(|arg| arg == "--mkpath"),
        "the remote path is created separately: {args_strs:?}"
    );
    if remote {
        assert!(args_strs.iter().any(|arg| arg == "--rsh"));
    } else {
        assert!(!args_strs.iter().any(|arg| arg == "--rsh"));
    }
}

#[test]
fn ensuring_a_remote_directory_sends_mkdir_p() {
    let runner = ScriptedRunner::new();
    runner.push_success();
    let syncer = Syncer::new(base_config(), runner.clone()).expect("config should validate");

    syncer
        .ensure_remote_directory(&networking(), Utf8Path::new("/remote/path"))
        .expect("the directory command should run");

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
    assert!(payload.contains("mkdir -p -- /remote/path"), "{payload}");
}

#[test]
fn a_failed_remote_directory_creation_is_an_error() {
    let runner = ScriptedRunner::new();
    runner.push_output(Some(1), "", "not a directory");
    let syncer = Syncer::new(base_config(), runner).expect("config should validate");

    let error = syncer
        .ensure_remote_directory(&networking(), Utf8Path::new("/remote/path"))
        .expect_err("a failed mkdir must fail");

    assert!(error.to_string().contains("mkdir"), "{error}");
    assert!(error.to_string().contains("not a directory"), "{error}");
}

/// A destination that begins with `-` must follow the operand terminator.
///
/// Without `--`, rsync reads such a path as an option and can exit zero
/// without transferring anything, which would make the recorded digest
/// describe a tree that never reached the instance.
#[test]
fn an_option_shaped_destination_follows_the_terminator() {
    let runner = ScriptedRunner::new();
    let syncer = Syncer::new(base_config(), runner).expect("config should validate");
    let source_dir = TempDir::new().expect("temp dir");
    let source = Utf8PathBuf::from_path_buf(source_dir.path().to_path_buf()).expect("utf8 path");
    let destination = SyncDestination::Local {
        path: Utf8PathBuf::from("-edest"),
    };

    let args = syncer
        .build_rsync_args(&source, &destination, RsyncFilter::Exact)
        .expect("args should build");
    let suffix = args
        .iter()
        .skip_while(|arg| arg.to_string_lossy() != "--")
        .map(|arg| arg.to_string_lossy().into_owned())
        .collect::<Vec<_>>();

    assert_eq!(
        suffix,
        vec![
            String::from("--"),
            format!("{source}/"),
            String::from("-edest")
        ],
        "nothing may follow the terminator except the two paths: {args:?}"
    );
}

/// A remote transfer must put its operand terminator immediately before the
/// paths, after `--rsh` and its value.
#[test]
fn a_remote_transfer_terminates_options_after_the_remote_shell() {
    let runner = ScriptedRunner::new();
    let syncer = Syncer::new(base_config(), runner).expect("config should validate");
    let source_dir = TempDir::new().expect("temp dir");
    let source = Utf8PathBuf::from_path_buf(source_dir.path().to_path_buf()).expect("utf8 path");
    let destination = SyncDestination::Remote {
        user: String::from("ubuntu"),
        host: String::from("1.2.3.4"),
        port: 22,
        path: Utf8PathBuf::from("/remote/path"),
    };

    let args = syncer
        .build_rsync_args(&source, &destination, RsyncFilter::Exact)
        .expect("args should build");
    let values = args
        .iter()
        .map(|arg| arg.to_string_lossy().into_owned())
        .collect::<Vec<_>>();

    let rsh_index = values
        .iter()
        .position(|arg| arg == "--rsh")
        .expect("the remote shell flag");
    assert_eq!(
        values.get(rsh_index + 2).map(String::as_str),
        Some("--"),
        "the terminator must follow the remote shell value: {values:?}"
    );
}

#[test]
fn the_remote_shell_quotes_an_identity_path_with_spaces() {
    let mut config = base_config();
    config.ssh_identity_file = Some(String::from("/home/user/My Keys/id_ed25519"));
    let runner = ScriptedRunner::new();
    let syncer = Syncer::new(config, runner).expect("config should validate");
    let destination = SyncDestination::Remote {
        user: String::from("ubuntu"),
        host: String::from("1.2.3.4"),
        port: 22,
        path: Utf8PathBuf::from("/remote/path"),
    };
    let source_dir = TempDir::new().expect("temp dir");
    let source = Utf8PathBuf::from_path_buf(source_dir.path().to_path_buf()).expect("utf8 path");

    let args = syncer
        .build_rsync_args(&source, &destination, RsyncFilter::GitIgnore)
        .expect("args should build");
    let rsh = args
        .windows(2)
        .find(|pair| {
            pair.first()
                .is_some_and(|arg| arg.to_string_lossy() == "--rsh")
        })
        .and_then(|pair| pair.get(1))
        .map(|value| value.to_string_lossy().into_owned())
        .expect("the remote shell value");

    assert!(
        rsh.contains("'/home/user/My Keys/id_ed25519'"),
        "the identity path must stay one shell word: {rsh}"
    );
}

#[test]
fn the_remote_shell_uses_rsync_quoting_for_the_program_and_apostrophes() {
    let mut config = base_config();
    config.ssh_bin = String::from("/opt/My Keys/ssh");
    config.ssh_identity_file = Some(String::from("/home/O'Brien/id_ed25519"));
    let runner = ScriptedRunner::new();
    let syncer = Syncer::new(config, runner).expect("config should validate");
    let destination = SyncDestination::Remote {
        user: String::from("ubuntu"),
        host: String::from("1.2.3.4"),
        port: 22,
        path: Utf8PathBuf::from("/remote/path"),
    };
    let source_dir = TempDir::new().expect("temp dir");
    let source = Utf8PathBuf::from_path_buf(source_dir.path().to_path_buf()).expect("utf8 path");

    let args = syncer
        .build_rsync_args(&source, &destination, RsyncFilter::GitIgnore)
        .expect("args should build");
    let rsh = args
        .windows(2)
        .find(|pair| {
            pair.first()
                .is_some_and(|arg| arg.to_string_lossy() == "--rsh")
        })
        .and_then(|pair| pair.get(1))
        .map(|value| value.to_string_lossy().into_owned())
        .expect("the remote shell value");

    assert!(
        rsh.starts_with("'/opt/My Keys/ssh' "),
        "the program path must stay one rsync token: {rsh}"
    );
    assert!(
        rsh.contains("'/home/O''Brien/id_ed25519'"),
        "an apostrophe must be doubled for rsync, not backslash-escaped: {rsh}"
    );
}
