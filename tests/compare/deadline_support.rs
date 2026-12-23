//! A bounded comparison refuses a runner that ignores transfer deadlines.

use super::test_helpers::{
    COMPARE_NOW_UNIX,
    CompareOutcome,
    compare_context_result,
    run_comparison,
};

#[test]
fn a_bounded_comparison_rejects_a_runner_that_ignores_deadlines() {
    let mut context = compare_context_result().expect("the comparison fixture should build");
    context.request.expires_at_unix_seconds = Some(COMPARE_NOW_UNIX + 3_600);
    context.runner.ignore_deadlines();

    run_comparison(&mut context).expect("the comparison harness should run");

    match context.outcome.as_ref() {
        Some(CompareOutcome::Failure(message)) => assert!(
            message.contains("ignores deadlines"),
            "the rejection must name deadline support: {message}"
        ),
        other => panic!("expected a rejected comparison, got {other:?}"),
    }
    assert_eq!(
        context.backend.create_calls(),
        0,
        "a refused comparison must not create an instance"
    );
    assert_eq!(
        context.backend.destroy_calls(),
        0,
        "a refused comparison must not attempt teardown"
    );
}
