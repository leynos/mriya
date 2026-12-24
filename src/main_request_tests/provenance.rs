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
