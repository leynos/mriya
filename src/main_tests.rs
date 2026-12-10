//! Unit tests for the `mriya` CLI binary implementation.
//!
//! Keeping these tests in a separate module helps keep `src/main.rs` focused
//! and within the repository's file size limits. The request-construction
//! tests live in the sibling [`main_request_tests`](super::main_request_tests)
//! module, which keeps both files inside the module-size budget.

use mriya::{CleanupFailure, RunCancellation, RunCleanupFailure, Signal};
use rstest::rstest;

use super::*;

async fn dispatch_with_hook<F, Fut>(hook: F) -> Result<i32, CliError>
where
    F: Fn(RunCommand, Cancellation) -> Fut + Send + Sync + 'static,
    Fut: Future<Output = Result<i32, CliError>> + Send + 'static,
{
    *RUN_COMMAND_HOOK.lock().await = Some(Box::new(move |cmd, cancellation| {
        Box::pin(hook(cmd, cancellation))
    }));
    let result = exec_run(
        RunCommand {
            instance_type: None,
            image: None,
            cloud_init: None,
            cloud_init_file: None,
            command: vec![String::from("echo")],
        },
        &Cancellation::never(),
    )
    .await;
    // Clear the hook after use to prevent interference with other tests
    *RUN_COMMAND_HOOK.lock().await = None;
    result
}

#[test]
fn validate_command_args_rejects_control_characters() {
    let err =
        validate_command_args(&[String::from("echo\tbad")]).expect_err("tab should be rejected");

    assert!(
        matches!(err, CliError::InvalidCommand(ref message) if message.contains("control characters")),
        "unexpected error: {err}"
    );
}

#[test]
fn validate_command_args_accepts_safe_arguments() {
    assert!(validate_command_args(&[String::from("echo"), String::from("ok")]).is_ok());
}

#[test]
fn render_remote_command_escapes_arguments() {
    let args = vec![
        String::from("echo"),
        String::from("a b"),
        String::from("c'd"),
    ];
    let rendered = render_remote_command(&args);

    assert_eq!(rendered, "echo 'a b' 'c'\\''d'");
}

fn mock_env(pairs: &[(&str, &str)]) -> mockable::MockEnv {
    let table: std::collections::HashMap<String, String> = pairs
        .iter()
        .map(|(key, value)| ((*key).to_owned(), (*value).to_owned()))
        .collect();
    let mut env = mockable::MockEnv::new();
    env.expect_string()
        .returning(move |key| table.get(key).cloned());
    env
}

fn echo_command() -> RunCommand {
    RunCommand {
        instance_type: None,
        image: None,
        cloud_init: None,
        cloud_init_file: None,
        command: vec![String::from("echo")],
    }
}

#[rstest]
#[case::config("config", |err: &CliError| matches!(err, CliError::Config(_)))]
#[case::sync("sync", |err: &CliError| matches!(err, CliError::Sync(_)))]
#[case::backend("backend", |err: &CliError| matches!(err, CliError::Backend(_)))]
#[case::run("run", |err: &CliError| matches!(err, CliError::Run(_)))]
fn fake_outcome_prefail_variants(#[case] mode: &str, #[case] predicate: fn(&CliError) -> bool) {
    let env = mock_env(&[
        ("MRIYA_FAKE_RUN_ENABLE", "1"),
        ("MRIYA_FAKE_RUN_PREFAIL", mode),
    ]);
    let outcome = test_backdoors::select_fake_outcome(&env).expect("prefail should be selected");
    let (mut stdout, mut stderr) = (Vec::new(), Vec::new());
    let err = test_backdoors::run_fake_outcome(&echo_command(), outcome, &mut stdout, &mut stderr)
        .expect_err("prefail should error");
    assert!(
        predicate(&err),
        "mode {mode} produced unexpected error: {err}"
    );
}

/// Selects the fake mode `mode` through an injected environment.
///
/// The environment is injected, so no case mutates the process environment.
/// The helper returns the outcome rather than a `Result`, which keeps the
/// selection assertion out of [`run_selected_fake_mode`] where a panic macro
/// would trip `clippy::panic_in_result_fn`, and it expects the selection
/// rather than panicking from an `unwrap_or_else` closure, which Whitaker's
/// `no_unwrap_or_else_panic` forbids. The calling test's name identifies the
/// mode.
fn selected_fake_mode(mode: &str) -> test_backdoors::FakeOutcome {
    let env = mock_env(&[
        ("MRIYA_FAKE_RUN_ENABLE", "1"),
        ("MRIYA_FAKE_RUN_MODE", mode),
    ]);
    test_backdoors::select_fake_outcome(&env).expect("the fake mode should be selected")
}

/// Runs the selected fake mode through the command that performs it.
///
/// `tests/cli_run.rs` is the counterpart that drives the ordinary binary with
/// the same variables and requires it to ignore them.
fn run_selected_fake_mode(mode: &str) -> Result<i32, CliError> {
    let outcome = selected_fake_mode(mode);
    let (mut stdout, mut stderr) = (Vec::new(), Vec::new());
    test_backdoors::run_fake_outcome(&echo_command(), outcome, &mut stdout, &mut stderr)
}

#[test]
fn fake_outcome_missing_exit_code_from_fake_mode() {
    let result = run_selected_fake_mode("missing-exit");

    assert!(
        matches!(result, Err(CliError::MissingExitCode)),
        "expected MissingExitCode, got {result:?}"
    );
}

#[test]
fn fake_outcome_reports_the_selected_exit_status() {
    let result = run_selected_fake_mode("exit-7");

    assert!(
        matches!(result, Ok(7)),
        "expected exit status 7, got {result:?}"
    );
}

#[test]
fn fake_outcome_prefers_a_run_mode_over_a_prefail_mode() {
    // Both modes are selected; a fake run models a completed run, so it must
    // win over the early-failure mode rather than depending on match order.
    let env = mock_env(&[
        ("MRIYA_FAKE_RUN_ENABLE", "1"),
        ("MRIYA_FAKE_RUN_MODE", "exit-0"),
        ("MRIYA_FAKE_RUN_PREFAIL", "backend"),
    ]);

    let outcome = test_backdoors::select_fake_outcome(&env)
        .expect("a selected fake run should short-circuit the real path");
    let (mut stdout, mut stderr) = (Vec::new(), Vec::new());
    let exit_code =
        test_backdoors::run_fake_outcome(&echo_command(), outcome, &mut stdout, &mut stderr)
            .expect("a selected fake run should report an exit code");

    assert_eq!(exit_code, 0, "the run mode should take precedence");
}

#[test]
fn fake_run_outcome_writes_the_streamed_output_it_simulates() {
    // The outcome owns its streams, so a test can assert exactly what a fake
    // run emits without capturing the harness's own stdout and stderr.
    let (mut stdout, mut stderr) = (Vec::new(), Vec::new());

    let exit_code = test_backdoors::run_fake_outcome(
        &echo_command(),
        test_backdoors::FakeOutcome::Run(test_backdoors::FakeRunMode::Exit7),
        &mut stdout,
        &mut stderr,
    )
    .expect("exit-7 reports an exit code rather than an error");

    assert_eq!(String::from_utf8_lossy(&stdout), "fake-stdout\n");
    assert_eq!(String::from_utf8_lossy(&stderr), "fake-stderr\n");
    assert_eq!(exit_code, 7);
}

#[rstest]
#[case::disabled(&[("MRIYA_FAKE_RUN_MODE", "exit-0")])]
#[case::enable_not_one(&[("MRIYA_FAKE_RUN_ENABLE", "0"), ("MRIYA_FAKE_RUN_MODE", "exit-0")])]
#[case::no_mode(&[("MRIYA_FAKE_RUN_ENABLE", "1")])]
fn fake_outcome_is_none_unless_enabled_and_selected(#[case] vars: &[(&str, &str)]) {
    let env = mock_env(vars);
    assert!(test_backdoors::select_fake_outcome(&env).is_none());
}

#[tokio::test]
async fn dispatch_uses_hook_result() {
    let result = dispatch_with_hook(|_, _| async { Ok(42) }).await;
    assert!(matches!(result, Ok(42)));
}

#[test]
fn parse_override_trims_and_accepts_nonempty_values() {
    let parsed = parse_override("--instance-type", "  DEV1-M  ")
        .expect("non-empty instance type override should parse");
    assert_eq!(parsed, "DEV1-M");
}

#[test]
fn parse_override_rejects_empty_or_whitespace_values() {
    let err = parse_override("--image", "   ").expect_err("whitespace override should fail");
    assert!(
        matches!(
            err,
            CliError::InvalidOverride {
                field: "--image",
                ..
            }
        ),
        "unexpected error: {err}"
    );
}

#[test]
fn apply_instance_overrides_updates_request() {
    let mut request = InstanceRequest::builder()
        .image_label("Ubuntu 24.04 Noble Numbat")
        .instance_type("DEV1-S")
        .zone("fr-par-1")
        .project_id("project")
        .architecture("x86_64")
        .build()
        .expect("base request should build");

    let args = RunCommand {
        instance_type: Some(String::from("  DEV1-M  ")),
        image: Some(String::from("  ubuntu-22-04  ")),
        cloud_init: None,
        cloud_init_file: None,
        command: vec![String::from("echo"), String::from("ok")],
    };

    apply_instance_overrides_with(&mut request, &args, &mock_env(&[]))
        .expect("valid instance overrides should apply");

    assert_eq!(request.instance_type, "DEV1-M");
    assert_eq!(request.image_label, "ubuntu-22-04");
}

#[test]
fn write_error_writes_cli_error() {
    let mut buf = Vec::new();
    let err = CliError::MissingExitCode;
    write_error(&mut buf, &err);
    let rendered = String::from_utf8(buf).expect("utf8");
    assert!(
        rendered.contains("remote command terminated without an exit status"),
        "rendered: {rendered}"
    );
}

/// A cleanup failure that makes a cancellation report incomplete teardown.
fn failed_cleanup() -> Box<RunCleanupFailure<ScalewayBackendError>> {
    Box::new(RunCleanupFailure {
        primary: None,
        output: None,
        cleanup: None,
        cleanup_verified: false,
        journal: None,
        interrupted: true,
        signal: Some(Signal::Interrupt),
        warnings: Vec::new(),
    })
}

/// A cancelled run carrying an optional cleanup failure.
fn cancelled_run(
    signal: Signal,
    cleanup: Option<Box<RunCleanupFailure<ScalewayBackendError>>>,
) -> RunError<ScalewayBackendError> {
    RunError::Cancelled(Box::new(RunCancellation {
        signal,
        cleanup,
        journal: None,
        warnings: Vec::new(),
    }))
}

/// A cancelled init carrying an optional cleanup failure.
fn cancelled_init(
    signal: Signal,
    cleanup: Option<Box<CleanupFailure>>,
) -> InitError<ScalewayBackendError> {
    InitError::Cancelled {
        message: String::from("interrupted"),
        signal,
        cleanup,
        journal: None,
    }
}

#[rstest]
#[case::run_sigint_clean(CliError::Run(Box::new(cancelled_run(Signal::Interrupt, None))), 130)]
#[case::run_sigterm_clean(CliError::Run(Box::new(cancelled_run(Signal::Terminate, None))), 143)]
#[case::run_failed_cleanup(
    CliError::Run(Box::new(cancelled_run(Signal::Interrupt, Some(failed_cleanup()),))),
    1
)]
#[case::init_sigint_clean(CliError::Init(Box::new(cancelled_init(Signal::Interrupt, None))), 130)]
#[case::init_sigterm_clean(CliError::Init(Box::new(cancelled_init(Signal::Terminate, None))), 143)]
#[case::init_failed_cleanup(
    CliError::Init(Box::new(cancelled_init(
        Signal::Interrupt,
        Some(Box::new(CleanupFailure::new())),
    ))),
    1
)]
#[case::other_failure(CliError::MissingExitCode, 1)]
fn exit_code_for_reports_cancellation_and_failure(#[case] error: CliError, #[case] expected: i32) {
    assert_eq!(exit_code_for(&error), expected);
}

#[rstest]
#[case::interrupt(cancelled_run(Signal::Interrupt, None), 130)]
#[case::terminate(cancelled_run(Signal::Terminate, None), 143)]
#[case::failed_cleanup(cancelled_run(Signal::Terminate, Some(failed_cleanup())), 1)]
#[case::other_failure(
    RunError::ProvisioningTimeout {
        message: String::from("late"),
    },
    1
)]
fn run_exit_code_reports_only_a_clean_cancellation(
    #[case] error: RunError<ScalewayBackendError>,
    #[case] expected: i32,
) {
    assert_eq!(run_exit_code(&error), expected);
}

#[rstest]
#[case::interrupt(cancelled_init(Signal::Interrupt, None), 130)]
#[case::terminate(cancelled_init(Signal::Terminate, None), 143)]
#[case::failed_cleanup(
    cancelled_init(Signal::Interrupt, Some(Box::new(CleanupFailure::new()))),
    1
)]
#[case::other_failure(InitError::Ledger(String::from("ledger failed")), 1)]
fn init_exit_code_reports_only_a_clean_cancellation(
    #[case] error: InitError<ScalewayBackendError>,
    #[case] expected: i32,
) {
    assert_eq!(init_exit_code(&error), expected);
}

/// Builds a teardown failure that completed a workload with `exit_code`.
fn teardown_failure_with_status(exit_code: Option<i32>) -> RunError<ScalewayBackendError> {
    RunError::Teardown {
        completed: Some(Box::new(mriya::ObservedRun {
            output: mriya::RemoteCommandOutput {
                exit_code,
                stdout: String::new(),
                stderr: String::new(),
            },
            pre_stdout: None,
            post_stdout: None,
        })),
        source: Box::new(ScalewayBackendError::Validation(String::from(
            "cannot delete",
        ))),
        warnings: Vec::new(),
    }
}

#[rstest]
#[case::status_7(Some(7), "remote command exited with status 7")]
#[case::status_0(Some(0), "remote command exited with status 0")]
#[case::missing(None, "remote command terminated without an exit status")]
fn teardown_failure_reports_the_preserved_remote_status(
    #[case] exit_code: Option<i32>,
    #[case] expected: &str,
) {
    let error = teardown_failure_with_status(exit_code);
    assert_eq!(
        error.exit_code(),
        exit_code,
        "the accessor must preserve the remote status through teardown"
    );

    let rendered = CliError::Run(Box::new(error)).to_string();
    assert!(
        rendered.contains("failed to destroy instance"),
        "the teardown failure must still be named: {rendered}"
    );
    assert!(
        rendered.contains(expected),
        "the preserved status must be reported: {rendered}"
    );
}
