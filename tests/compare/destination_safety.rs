//! Regression tests for comparison destination safety and path-resolution
//! expiry.
//!
//! A comparison transfers each arm once with `--delete`. If mounting the cache
//! changes how an arm destination resolves on the guest, the second check must
//! reject the overlap before the mount and the arm transfer start. A guest
//! path-resolution call stopped at the declared lifetime must tear down and
//! record `expired`, not `failed`.

use mriya::RunStatus;

use super::test_helpers::{
    COMPARE_NOW_UNIX,
    CompareContext,
    CompareOutcome,
    compare_context_result,
    run_comparison,
};

/// Returns the comparison's failure message.
fn failure_message(context: &CompareContext) -> &str {
    match context.outcome.as_ref() {
        Some(CompareOutcome::Failure(message)) => message,
        other => panic!("expected a failed comparison, got {other:?}"),
    }
}

/// Reports whether any invocation ran the cache mount.
fn mount_ran(context: &CompareContext) -> bool {
    context.runner.invocations().iter().any(|invocation| {
        invocation
            .args
            .iter()
            .any(|arg| arg.to_string_lossy().contains("mount /dev/vdb"))
    })
}

/// Reports whether any invocation ran rsync.
fn transfer_ran(context: &CompareContext) -> bool {
    context
        .runner
        .invocations()
        .iter()
        .any(|invocation| invocation.program == "rsync")
}

/// Reports whether the manifest recorded an outcome status.
fn manifest_status(context: &CompareContext) -> RunStatus {
    context
        .manifest
        .as_ref()
        .expect("the comparison should record a manifest")
        .outcome
        .status
}

#[test]
fn a_mount_that_changes_an_arm_resolution_is_refused_before_transfer() {
    let mut context = compare_context_result().expect("the comparison fixture should build");
    context.request.volume_id = Some(String::from("vol-cache"));
    // Before mounting, the mount and both arms are disjoint. After the mount
    // the guest resolves the candidate arm inside the cache mount.
    context.runner.push_realpath_output(
        Some(0),
        "/mriya\0/remote/path/baseline\0/remote/path/candidate\0",
        "",
    );
    context.runner.push_realpath_output(
        Some(0),
        "/mriya\0/remote/path/baseline\0/mriya/candidate\0",
        "",
    );

    run_comparison(&mut context).expect("the comparison harness should run");

    let message = failure_message(&context);
    assert!(
        message.contains("overlaps the cache mount"),
        "the post-mount overlap must be rejected: {message}"
    );
    assert!(mount_ran(&context), "the cache mount must have run");
    assert!(!transfer_ran(&context), "no arm transfer may run");
    assert_eq!(context.backend.create_calls(), 1);
    assert_eq!(
        context.backend.detach_calls(),
        1,
        "the cache must be detached before teardown"
    );
    assert_eq!(
        context.backend.destroy_calls(),
        1,
        "the instance must be destroyed after the post-mount refusal"
    );
    assert_eq!(manifest_status(&context), RunStatus::Failed);
}

#[test]
fn a_path_resolution_deadline_stop_records_expired_and_tears_down() {
    let mut context = compare_context_result().expect("the comparison fixture should build");
    context.request.volume_id = Some(String::from("vol-cache"));
    context.request.expires_at_unix_seconds = Some(COMPARE_NOW_UNIX + 3_600);
    context.runner.push_realpath_deadline();

    run_comparison(&mut context).expect("the comparison harness should run");

    let message = failure_message(&context);
    assert!(
        message.contains("expired"),
        "the deadline stop must be reported as an expiry: {message}"
    );
    assert_eq!(
        manifest_status(&context),
        RunStatus::Expired,
        "the manifest must record an expired outcome"
    );
    assert!(!mount_ran(&context), "the mount must not run after a stop");
    assert!(!transfer_ran(&context), "no arm transfer may run");
    assert_eq!(context.backend.create_calls(), 1);
    assert_eq!(
        context.backend.detach_calls(),
        1,
        "the cache must be detached before teardown"
    );
    assert_eq!(
        context.backend.destroy_calls(),
        1,
        "the instance must be destroyed after the stop"
    );
}
