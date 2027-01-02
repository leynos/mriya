//! Request provenance seams: injected expiry and run-identifier sources.

use super::*;

#[test]
fn request_expiry_is_computed_from_the_injected_clock() {
    let cli = Cli::try_parse_from(["mriya", "run", "--", "echo"]).expect("the run should parse");
    let Cli::Run(command) = cli else {
        panic!("the arguments should select the run subcommand");
    };
    let fixed = 1_700_000_000_u64;
    let (_backend, request) = build_backend_and_request_with(
        &default_config(),
        &command.overrides,
        &RequestSeams {
            env: &unset_environment(),
            clock: &FixedExpiryClock(fixed),
            run_ids: &FixedRunIds("run-fixed"),
        },
    )
    .expect("the request should build");

    assert_eq!(
        request.expires_at_unix_seconds,
        Some(fixed + u64::from(default_config().max_lifetime_minutes) * 60),
        "the expiry must be computed from the injected clock, not the process clock"
    );
}

#[test]
fn request_uses_the_injected_run_identifier() {
    let cli = Cli::try_parse_from(["mriya", "run", "--", "echo"]).expect("the run should parse");
    let Cli::Run(command) = cli else {
        panic!("the arguments should select the run subcommand");
    };
    let (_backend, request) = build_backend_and_request_with(
        &default_config(),
        &command.overrides,
        &RequestSeams {
            env: &unset_environment(),
            clock: &FixedExpiryClock(1_700_000_000),
            run_ids: &FixedRunIds("run-from-fixed-source"),
        },
    )
    .expect("the request should build");

    assert_eq!(
        request.run_id.as_deref(),
        Some("run-from-fixed-source"),
        "the request identifier must come from the injected source"
    );
}

#[test]
fn command_deadline_uses_a_declared_request_expiry_unchanged() {
    let declared = std::time::Instant::now() + std::time::Duration::from_secs(90);

    let resolved = crate::commands::resolve_command_deadline(Some(declared), &FailingExpiryClock)
        .expect("a declared deadline must not need the clock");

    assert_eq!(
        resolved, declared,
        "the command bound must reuse the request's resolved instant"
    );
}

#[test]
fn command_deadline_falls_back_through_the_injected_clock() {
    let before = std::time::Instant::now();

    let resolved =
        crate::commands::resolve_command_deadline(None, &FixedExpiryClock(1_700_000_000))
            .expect("the fixed clock should be readable");
    let after = std::time::Instant::now();

    assert!(
        resolved >= before + mriya::run::DEFAULT_COMMAND_LIFETIME,
        "the fallback must be the default lifetime ahead of the call"
    );
    assert!(
        resolved <= after + mriya::run::DEFAULT_COMMAND_LIFETIME,
        "the fallback must not exceed the default lifetime by more than the call took"
    );
}

#[test]
fn command_deadline_reports_a_failing_clock_instead_of_dropping_the_bound() {
    let err = crate::commands::resolve_command_deadline(None, &FailingExpiryClock)
        .expect_err("a failing clock must be reported");

    assert!(err.to_string().contains("clock"), "{err}");
}
