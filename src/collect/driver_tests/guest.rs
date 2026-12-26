//! Tests for the guest digest directory lifecycle and bounded commands.

use rstest::rstest;

use super::{
    super::{CollectStatus, CollectionRequest, Collector},
    fixture::{Fixture, fast_policy, fixture},
};
use crate::{sync::SyncError, test_support::ScriptedRunner};

/// Stages a pre-written digest listing so the scripted fetch reads it back.
fn stage_listing(
    request: &CollectionRequest,
    guest_directory: &str,
    listing: &[u8],
) -> Result<(), std::io::Error> {
    let dir = cap_std::fs_utf8::Dir::open_ambient_dir(
        request.destination(),
        cap_std::ambient_authority(),
    )?;
    let relative = guest_directory.trim_start_matches('/');
    let staged = format!(".mriya-collect/{relative}/0.sha256");
    if let Some(parent) = camino::Utf8Path::new(&staged).parent() {
        dir.create_dir_all(parent)?;
    }
    dir.write(staged, listing)
}

#[rstest]
#[case::fetch_read_failure(None)]
#[case::successful_listing_read(Some(&b""[..]))]
fn the_staging_directory_is_removed_after_the_digest_step(
    #[case] staged_listing: Option<&[u8]>,
) -> Result<(), std::io::Error> {
    let fx = fixture(&["results"]);
    let collector =
        Collector::new(&fx.syncer, &fx.networking, &fx.request).with_policy(fast_policy(1));
    if let Some(listing) = staged_listing {
        stage_listing(&fx.request, collector.guest_directory(), listing)?;
    }
    assert_staging_cleaned(&fx, &collector, staged_listing.is_some());
    Ok(())
}

/// Runs the collector with a staged listing and asserts cleanup and status.
fn assert_staging_cleaned(
    fx: &Fixture,
    collector: &Collector<'_, ScriptedRunner>,
    has_listing: bool,
) {
    // Guest directory setup, digest command, digest fetch, transfer, cleanup.
    fx.runner.push_success();
    fx.runner.push_success();
    fx.runner.push_success();
    fx.runner.push_success();
    fx.runner.push_success();

    let report = collector.run(&mockable::DefaultEnv);
    assert_eq!(report.paths.len(), 1);

    let path = report.paths.first().expect("one path report");
    let expected = if has_listing {
        CollectStatus::Collected
    } else {
        CollectStatus::Unverified
    };
    assert_eq!(path.status, expected, "staged={has_listing}: {path:?}");
    assert!(
        !fx.request.staging_directory().exists(),
        "the staging directory must not remain in the destination"
    );
}

#[test]
fn the_guest_directory_is_created_exclusively_and_removed_after_collection() {
    let fx = fixture(&["results"]);
    fx.runner.push_success();
    fx.runner.push_exit_code(1);
    fx.runner.push_success();
    fx.runner.push_success();

    let collector =
        Collector::new(&fx.syncer, &fx.networking, &fx.request).with_policy(fast_policy(1));
    let guest_directory = collector.guest_directory().to_owned();
    drop(collector.run(&mockable::DefaultEnv));

    let invocations = fx.runner.invocations();
    let setup = invocations.first().expect("setup runs first");
    assert_eq!(setup.program, "ssh");
    assert_eq!(
        setup.args.last().and_then(|arg| arg.to_str()),
        Some(format!("mkdir -- {guest_directory}").as_str()),
        "the guest directory is created exclusively with mkdir"
    );
    let cleanup = invocations.last().expect("cleanup runs last");
    assert_eq!(cleanup.program, "ssh");
    assert_eq!(
        cleanup.args.last().and_then(|arg| arg.to_str()),
        Some(format!("rm -rf -- {guest_directory}").as_str()),
        "the guest directory is removed after collection"
    );
}

#[test]
fn a_timed_out_digest_attempt_is_retried_and_reported() {
    let fx = fixture(&["results"]);
    fx.runner.push_success();
    for _ in 0..2 {
        fx.runner.push_error(SyncError::DeadlineExceeded {
            program: String::from("ssh"),
            stop_note: String::new(),
        });
    }
    fx.runner.push_success();
    fx.runner.push_success();

    let report = Collector::new(&fx.syncer, &fx.networking, &fx.request)
        .with_policy(fast_policy(2))
        .run(&mockable::DefaultEnv);

    let path = report.paths.first().expect("one path report");
    assert_eq!(path.status, CollectStatus::Unverified);
    assert!(
        path.last_error
            .as_deref()
            .is_some_and(|reason| reason.contains("declared lifetime")),
        "the timeout reason must be reported: {:?}",
        path.last_error
    );
    assert_eq!(
        fx.runner.invocations().len(),
        5,
        "setup, two timed-out digest commands, the transfer and cleanup: {:?}",
        fx.runner.invocations()
    );
}

#[test]
fn every_guest_command_carries_an_absolute_deadline() {
    let fx = fixture(&["results"]);
    fx.runner.push_success();
    fx.runner.push_success();
    fx.runner.push_success();
    fx.runner.push_success();
    fx.runner.push_success();
    let before = std::time::Instant::now();

    drop(
        Collector::new(&fx.syncer, &fx.networking, &fx.request)
            .with_policy(fast_policy(1))
            .run(&mockable::DefaultEnv),
    );

    let deadlines = fx.runner.deadlines();
    assert_eq!(
        deadlines.len(),
        3,
        "setup, digest command and cleanup must all be bounded"
    );
    let limit = before
        + std::time::Duration::from_secs(u64::from(
            crate::sync::COLLECTION_COMMAND_TIMEOUT_SECONDS,
        ))
        + std::time::Duration::from_secs(1);
    for deadline in deadlines {
        assert!(
            deadline >= before && deadline <= limit,
            "each deadline must be in the near future: {deadline:?}"
        );
    }
}

#[test]
fn a_setup_failure_still_transfers_but_marks_verification_unavailable() {
    let fx = fixture(&["results"]);
    fx.runner.push_exit_code(1);
    fx.runner.push_success();
    fx.runner.push_success();

    let report = Collector::new(&fx.syncer, &fx.networking, &fx.request)
        .with_policy(fast_policy(1))
        .run(&mockable::DefaultEnv);

    let path = report.paths.first().expect("one path report");
    assert_eq!(path.status, CollectStatus::Unverified);
    assert!(
        path.last_error
            .as_deref()
            .is_some_and(|reason| reason.contains("guest digest directory")),
        "the setup failure must be reported: {:?}",
        path.last_error
    );
    assert_eq!(
        fx.runner.invocations().len(),
        3,
        "setup, transfer and cleanup run; the digest step is skipped: {:?}",
        fx.runner.invocations()
    );
}
