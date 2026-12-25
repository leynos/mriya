//! Tests for rsync argument construction and sync behaviour.

use std::ffi::OsString;

use camino::Utf8Path;
use rstest::rstest;
use tempfile::TempDir;

use super::{
    super::{
        transfer::{RsyncFilter, RsyncTransfer},
        *,
    },
    fixtures::base_config,
};
use crate::test_support::ScriptedRunner;

/// The options every sync passes before its operands.
const COMMON_OPTIONS: [&str; 5] = [
    "-az",
    "--delete",
    "--filter=:- .gitignore",
    "--exclude",
    ".git",
];

/// Builds the complete local argv the builder must produce.
fn expected_local_args(source: &Utf8Path, destination: &str) -> Vec<OsString> {
    COMMON_OPTIONS
        .into_iter()
        .map(OsString::from)
        .chain([
            OsString::from("--"),
            OsString::from(format!("{source}/")),
            OsString::from(destination),
        ])
        .collect()
}

/// Builds the complete remote argv for the deterministic base configuration.
///
/// The base configuration carries no identity file, so the remote shell holds
/// only the port and the two fixed options and no `HOME` lookup can vary it.
fn expected_remote_args(source: &Utf8Path, destination: &str) -> Vec<OsString> {
    COMMON_OPTIONS
        .into_iter()
        .map(OsString::from)
        .chain([
            OsString::from("--rsh"),
            OsString::from(concat!(
                "\"ssh\" \"-p\" \"2222\" \"-o\" \"BatchMode=yes\" ",
                "\"-o\" \"StrictHostKeyChecking=no\" ",
                "\"-o\" \"UserKnownHostsFile=/dev/null\"",
            )),
            OsString::from("--"),
            OsString::from(format!("{source}/")),
            OsString::from(destination),
        ])
        .collect()
}

/// A syncer whose remote shell does not depend on the process environment.
fn syncer_without_identity(base_config: SyncConfig) -> Syncer<ScriptedRunner> {
    let config = SyncConfig {
        ssh_identity_file: None,
        ..base_config
    };
    Syncer::new(config, ScriptedRunner::new()).expect("config should validate")
}

fn utf8_temp_dir() -> (TempDir, Utf8PathBuf) {
    let dir = TempDir::new().expect("temp dir");
    let path = Utf8PathBuf::from_path_buf(dir.path().to_path_buf()).expect("utf8 path");
    (dir, path)
}

#[rstest]
fn build_rsync_args_local_pins_complete_argv(base_config: SyncConfig) {
    let syncer = syncer_without_identity(base_config);
    let (_source_dir, source) = utf8_temp_dir();
    let destination = SyncDestination::Local {
        path: Utf8PathBuf::from("/tmp/dst"),
    };

    let args = syncer
        .build_rsync_args(&source, &destination, &mockable::DefaultEnv)
        .expect("args should build");

    assert_eq!(
        args,
        expected_local_args(&source, "/tmp/dst"),
        "the local argv must keep every option before the terminator"
    );
}

#[rstest]
fn build_rsync_args_exact_deletes_excluded_destination_metadata(base_config: SyncConfig) {
    let syncer = syncer_without_identity(base_config);
    let (_source_dir, source) = utf8_temp_dir();
    let destination = SyncDestination::Local {
        path: Utf8PathBuf::from("/tmp/dst"),
    };
    let transfer = RsyncTransfer::new(&source, &destination, RsyncFilter::Exact);

    let args = syncer
        .build_rsync_args_with_filter(&transfer, &mockable::DefaultEnv)
        .expect("args should build");

    assert_eq!(
        args,
        vec![
            OsString::from("-az"),
            OsString::from("--delete"),
            OsString::from("--checksum"),
            OsString::from("--delete-excluded"),
            OsString::from("--exclude"),
            OsString::from(".git"),
            OsString::from("--"),
            OsString::from(format!("{source}/")),
            OsString::from("/tmp/dst"),
        ],
        "an exact transfer must remove excluded destination metadata and exclude .git files too"
    );
}

#[rstest]
fn build_rsync_args_remote_pins_complete_argv(base_config: SyncConfig) {
    let syncer = syncer_without_identity(base_config);
    let (_source_dir, source) = utf8_temp_dir();
    let destination = SyncDestination::Remote {
        user: String::from("ubuntu"),
        host: String::from("1.2.3.4"),
        port: 2222,
        path: Utf8PathBuf::from("/remote"),
    };

    let args = syncer
        .build_rsync_args(&source, &destination, &mockable::DefaultEnv)
        .expect("args should build");

    assert_eq!(
        args,
        expected_remote_args(&source, "ubuntu@1.2.3.4:/remote"),
        "the remote argv must place -- after the --rsh value and before both operands"
    );
}

/// A cwd-relative source whose name begins with `-e` must reach rsync as an
/// operand, not as the `-e`/`--rsh` option.
#[rstest]
fn build_rsync_args_terminates_options_before_option_shaped_source(base_config: SyncConfig) {
    let source_dir = tempfile::Builder::new()
        .prefix("-e")
        .tempdir_in(".")
        .expect("cwd-relative temp dir");
    let name = source_dir
        .path()
        .file_name()
        .expect("temp dir has a name")
        .to_str()
        .expect("temp dir name is UTF-8")
        .to_owned();
    let source = Utf8PathBuf::from(&name);
    assert!(
        source.is_dir(),
        "the fixture must exist relative to the process working directory"
    );

    let syncer = syncer_without_identity(base_config);
    let destination = SyncDestination::Local {
        path: Utf8PathBuf::from("/tmp/dst"),
    };
    let args = syncer
        .build_rsync_args(&source, &destination, &mockable::DefaultEnv)
        .expect("args should build");

    let terminator = args
        .len()
        .checked_sub(3)
        .expect("the argv ends with --, the source and the destination");
    assert_eq!(
        args.get(terminator),
        Some(&OsString::from("--")),
        "the terminator must be third-last: {args:?}"
    );
    assert_eq!(
        args.get(terminator + 1),
        Some(&OsString::from(format!("{name}/"))),
        "the option-shaped source must be second-last: {args:?}"
    );
    let leading = args
        .get(..terminator)
        .expect("the terminator is inside the argv");
    assert!(
        !leading
            .iter()
            .any(|arg| arg.to_string_lossy().contains(&name)),
        "no option may carry the source name: {args:?}"
    );
}

/// A destination that begins with `-` must also follow the terminator; the
/// builder does not require the destination to exist.
#[rstest]
fn build_rsync_args_keeps_option_shaped_destination_after_terminator(base_config: SyncConfig) {
    let syncer = syncer_without_identity(base_config);
    let (_source_dir, source) = utf8_temp_dir();
    let destination = SyncDestination::Local {
        path: Utf8PathBuf::from("-edest"),
    };

    let args = syncer
        .build_rsync_args(&source, &destination, &mockable::DefaultEnv)
        .expect("args should build");

    assert_eq!(
        args.last(),
        Some(&OsString::from("-edest")),
        "the option-shaped destination must be the final operand: {args:?}"
    );
    let terminator = args
        .len()
        .checked_sub(3)
        .expect("the argv ends with --, the source and the destination");
    assert_eq!(
        args.get(terminator),
        Some(&OsString::from("--")),
        "the destination must sit after the terminator: {args:?}"
    );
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

/// A bounded transfer supplies its deadline to the runner.
///
/// The comparison's arm transfer uses this entry point so a transfer cannot
/// outrun the declared lifetime; the recorded deadline is the proof that the
/// bound reached the runner rather than being dropped on the way.
#[rstest]
fn a_bounded_transfer_supplies_its_deadline(base_config: SyncConfig) {
    let runner = ScriptedRunner::new();
    runner.push_success();
    let syncer = Syncer::new(base_config, runner).expect("config should validate");
    let destination = SyncDestination::Local {
        path: Utf8PathBuf::from("/tmp/dst"),
    };
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);

    syncer
        .sync_staged_until(
            StagedTransfer {
                source: Utf8Path::new("/"),
                destination: &destination,
                deadline,
            },
            &mockable::DefaultEnv,
        )
        .expect("a zero-status transfer succeeds");

    assert_eq!(syncer.runner().deadlines(), vec![deadline]);
}

/// A runner that leaves `supports_deadlines` at its default ignores bounds.
///
/// Implementing only `run` is the documented contract for a runner without
/// deadline support, so the bounded transfer must refuse it before starting
/// any command. Every invocation is counted so the refusal test can prove the
/// runner was never reached.
struct DefaultDeadlineRunner {
    /// Number of commands this runner was asked to run.
    calls: std::sync::Arc<std::sync::atomic::AtomicUsize>,
}

impl DefaultDeadlineRunner {
    /// Creates a runner with its own invocation counter.
    fn new() -> Self {
        Self {
            calls: std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0)),
        }
    }
}

impl CommandRunner for DefaultDeadlineRunner {
    fn run(&self, _program: &str, _args: &[OsString]) -> Result<CommandOutput, SyncError> {
        self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Ok(CommandOutput {
            code: Some(0),
            stdout: String::new(),
            stderr: String::new(),
        })
    }
}

/// A bounded transfer refuses a runner whose bounded methods ignore the bound.
#[rstest]
fn a_bounded_transfer_refuses_a_runner_that_ignores_deadlines(base_config: SyncConfig) {
    let runner = DefaultDeadlineRunner::new();
    let calls = std::sync::Arc::clone(&runner.calls);
    let syncer = Syncer::new(base_config, runner).expect("config should validate");
    assert!(
        !syncer.supports_deadlines(),
        "the default runner reports no deadline support"
    );
    let destination = SyncDestination::Local {
        path: Utf8PathBuf::from("/tmp/dst"),
    };
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);

    let err = syncer
        .sync_staged_until(
            StagedTransfer {
                source: Utf8Path::new("/"),
                destination: &destination,
                deadline,
            },
            &mockable::DefaultEnv,
        )
        .expect_err("a runner that ignores deadlines must be refused");

    assert!(
        matches!(err, SyncError::DeadlineUnsupported { ref program } if program == "rsync"),
        "the refusal must name the bounded program: {err:?}"
    );
    assert_eq!(
        calls.load(std::sync::atomic::Ordering::SeqCst),
        0,
        "the unsupported runner must not be invoked"
    );
}

/// A bounded transfer stopped at its deadline is reported as such.
#[rstest]
fn a_bounded_transfer_stopped_at_its_deadline_reports_expiry(base_config: SyncConfig) {
    let runner = ScriptedRunner::new();
    runner.push_error(SyncError::DeadlineExceeded {
        program: String::from("rsync"),
        stop_note: String::new(),
    });
    let syncer = Syncer::new(base_config, runner).expect("config should validate");
    let destination = SyncDestination::Local {
        path: Utf8PathBuf::from("/tmp/dst"),
    };
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);

    let err = syncer
        .sync_staged_until(
            StagedTransfer {
                source: Utf8Path::new("/"),
                destination: &destination,
                deadline,
            },
            &mockable::DefaultEnv,
        )
        .expect_err("a deadline stop is an error");

    assert!(
        matches!(err, SyncError::DeadlineExceeded { .. }),
        "the typed expiry must survive: {err:?}"
    );
}
