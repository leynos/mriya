//! Dry-run tests for the expiry sweep.
//!
//! A dry run must report exactly the volumes a real sweep would select, and
//! must not present an unknown inventory as a reclaimable count.

use super::{
    DEFAULT_SCW_BIN,
    Janitor,
    JanitorConfig,
    expired_tests_support::{FIXED_CLOCK, queue_detail, queue_volumes},
};
use crate::test_support::ScriptedRunner;

/// Builds a dry-run janitor whose sweep time is fixed.
fn dry_run_janitor(runner: &ScriptedRunner) -> Janitor<ScriptedRunner> {
    let cfg = JanitorConfig::expired("project", DEFAULT_SCW_BIN)
        .expect("config")
        .with_dry_run(true);
    Janitor::new(cfg, runner.clone()).with_clock(&FIXED_CLOCK)
}

#[test]
fn a_dry_run_reports_only_reclaimable_orphans() {
    let runner = ScriptedRunner::new();
    runner.push_output(
        Some(0),
        crate::test_support::json_servers(&[("srv-live", "fr-par-1", &[])]),
        "",
    );
    queue_detail(&runner);
    queue_volumes(
        &runner,
        &[
            (
                "vol-root",
                "fr-par-1",
                &["mriya", "ephemeral", "mriya-expires-100"],
            ),
            (
                "vol-orphan",
                "fr-par-1",
                &["mriya", "ephemeral", "mriya-expires-100"],
            ),
        ],
    );
    queue_volumes(&runner, &[]);

    let summary = dry_run_janitor(&runner)
        .sweep()
        .expect("the dry run should succeed");

    assert_eq!(summary.matched_volumes, 1);
    assert!(summary.dry_run);
    assert!(
        !runner.invocations().iter().any(|call| call
            .args
            .iter()
            .any(|arg| arg.to_string_lossy() == "delete")),
        "a dry run must not delete anything: {:?}",
        runner.invocations()
    );
}

#[test]
fn a_dry_run_fails_when_an_attachment_inventory_is_unreadable() {
    let runner = ScriptedRunner::new();
    runner.push_output(
        Some(0),
        crate::test_support::json_servers(&[("srv-live", "fr-par-1", &[])]),
        "",
    );
    runner.push_failure(1);

    let err = dry_run_janitor(&runner)
        .sweep()
        .expect_err("an unreadable inventory must fail the dry run");

    assert!(
        err.to_string().contains("could not read attached volumes"),
        "{err}"
    );
}

/// A dry run compares expiry tags against its injected clock's second.
#[test]
fn a_dry_run_uses_the_injected_clock_second() {
    let runner = ScriptedRunner::new();
    runner.push_output(
        Some(0),
        crate::test_support::json_servers(&[
            (
                "srv-at-second",
                "fr-par-1",
                &["mriya", "ephemeral", "mriya-expires-1000"],
            ),
            (
                "srv-after-second",
                "fr-par-1",
                &["mriya", "ephemeral", "mriya-expires-1001"],
            ),
        ]),
        "",
    );
    queue_detail(&runner);
    queue_detail(&runner);
    queue_volumes(&runner, &[]);
    queue_volumes(&runner, &[]);

    let summary = dry_run_janitor(&runner)
        .sweep()
        .expect("the dry run should succeed");

    assert_eq!(
        summary.matched_servers, 1,
        "only the server expiring at the clock's second is matched"
    );
}
