//! Tests for the guest digest directory lifecycle and bounded commands.

use rstest::rstest;

use super::{
    super::{CollectStatus, CollectionRequest, Collector},
    fixture::{
        ExpectedOutcome,
        Fixture,
        assert_invocations,
        assert_path_outcome,
        collector_for,
        fast_policy,
        fixture,
        push_successes,
        single_path,
    },
};
use crate::test_support::ScriptedRunner;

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
    let collector = collector_for(&fx, fast_policy(1));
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
    // Guest directory setup, boundary check, digest command, digest fetch,
    // transfer and cleanup.
    push_successes(fx, 6);

    let report = collector.run(&mockable::DefaultEnv);
    assert_eq!(report.paths.len(), 1);

    let path = single_path(&report);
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
    push_successes(&fx, 2);
    fx.runner.push_exit_code(1);
    push_successes(&fx, 2);

    let collector = collector_for(&fx, fast_policy(1));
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
fn a_dropped_digest_connection_is_retried_and_reported() {
    let fx = fixture(&["results"]);
    fx.runner.push_success();
    fx.runner.push_success();
    for _ in 0..2 {
        fx.runner.push_output(
            Some(255),
            "",
            "ssh: connect to host: Connection reset by peer",
        );
    }
    fx.runner.push_success();
    fx.runner.push_success();

    let report = collector_for(&fx, fast_policy(2)).run(&mockable::DefaultEnv);

    let path = single_path(&report);
    assert_path_outcome(
        path,
        &ExpectedOutcome {
            status: CollectStatus::Unverified,
            attempts: 1,
            fragment: "status 255",
        },
        "the dropped-connection reason must be reported",
    );
    assert_invocations(
        &fx,
        6,
        "setup, boundary check, two dropped digest connections, the transfer and cleanup",
    );
}

#[test]
fn the_digest_command_and_short_commands_have_independent_deadlines() {
    let fx = fixture(&["results"]);
    push_successes(&fx, 6);
    let before = std::time::Instant::now();

    drop(collector_for(&fx, fast_policy(1)).run(&mockable::DefaultEnv));

    let deadlines = fx.runner.deadlines();
    assert_eq!(
        deadlines.len(),
        4,
        "setup, boundary check, digest and cleanup must all be bounded"
    );
    let short_limit = before
        + std::time::Duration::from_secs(u64::from(
            crate::sync::COLLECTION_COMMAND_TIMEOUT_SECONDS,
        ))
        + std::time::Duration::from_secs(1);
    let digest_limit = before
        + crate::collect::DEFAULT_COLLECTION_DIGEST_TIMEOUT
        + std::time::Duration::from_secs(1);
    for deadline in deadlines.iter().take(2).chain(deadlines.iter().skip(3)) {
        assert!(
            *deadline >= before && *deadline <= short_limit,
            "short command deadline must be near the command budget: {deadline:?}"
        );
    }
    let digest = deadlines.get(2).expect("digest deadline");
    assert!(
        *digest >= before && *digest <= digest_limit,
        "digest deadline must use the default digest timeout: {digest:?}"
    );
}

#[test]
fn a_custom_digest_timeout_sets_the_digest_deadline() {
    let fx = fixture(&["results"]);
    push_successes(&fx, 6);
    let custom = std::time::Duration::from_secs(123);
    let before = std::time::Instant::now();

    let policy = super::super::CollectionPolicy {
        max_attempts: 1,
        retry_delay: std::time::Duration::ZERO,
        digest_timeout: custom,
    };
    drop(collector_for(&fx, policy).run(&mockable::DefaultEnv));

    let deadlines = fx.runner.deadlines();
    let digest = deadlines.get(2).expect("digest deadline");
    assert!(
        *digest >= before + custom
            && *digest <= before + custom + std::time::Duration::from_secs(1),
        "the configured digest timeout must bound the digest command: {digest:?}"
    );
}

#[test]
fn a_digest_deadline_expiry_is_not_retried() {
    let fx = fixture(&["results"]);
    fx.runner.push_success();
    fx.runner.push_success();
    fx.runner
        .push_error(crate::sync::SyncError::DeadlineExceeded {
            program: String::from("ssh"),
            stop_note: String::new(),
        });
    fx.runner.push_success();
    fx.runner.push_success();

    let report = collector_for(&fx, fast_policy(3)).run(&mockable::DefaultEnv);

    let path = single_path(&report);
    assert_path_outcome(
        path,
        &ExpectedOutcome {
            status: CollectStatus::Unverified,
            attempts: 1,
            fragment: "timed out",
        },
        "deadline expiry must be reported as a digest timeout",
    );
    assert_invocations(
        &fx,
        5,
        "setup, boundary check, one timed-out digest, transfer and cleanup",
    );
}

#[test]
fn a_digest_boundary_rejection_fails_the_path_without_transfer() {
    let fx = fixture(&["results/link/file.txt"]);
    fx.runner.push_success();
    fx.runner.push_success();
    fx.runner.push_output(
        Some(42),
        "",
        "mriya: symbolic link component: ./results/link\n",
    );
    fx.runner.push_success();

    let report = collector_for(&fx, fast_policy(1)).run(&mockable::DefaultEnv);

    let path = single_path(&report);
    assert_path_outcome(
        path,
        &ExpectedOutcome {
            status: CollectStatus::Failed,
            attempts: 0,
            fragment: "symbolic link component",
        },
        "the digest rejection must be reported",
    );
    assert!(
        path.verification.is_none(),
        "a rejected digest has no verification"
    );
    assert_invocations(
        &fx,
        4,
        "setup, boundary check, rejected digest and cleanup only",
    );
}

#[test]
fn a_symbolic_link_component_fails_the_path_without_digest_or_transfer() {
    let fx = fixture(&["results/link/file.txt"]);
    fx.runner.push_success();
    fx.runner.push_output(
        Some(42),
        "",
        "mriya: symbolic link component: ./results/link\n",
    );
    fx.runner.push_success();

    let report = collector_for(&fx, fast_policy(1)).run(&mockable::DefaultEnv);

    let path = single_path(&report);
    assert_path_outcome(
        path,
        &ExpectedOutcome {
            status: CollectStatus::Failed,
            attempts: 0,
            fragment: "symbolic link component",
        },
        "the symlink rejection must be reported",
    );
    assert!(
        path.verification.is_none(),
        "a rejected path has no verification"
    );
    let invocations = fx.runner.invocations();
    assert_invocations(&fx, 3, "setup, boundary check and cleanup only");
    assert!(
        !invocations.iter().any(|invocation| {
            invocation.command_string().contains("sha256sum") || invocation.program == "rsync"
        }),
        "a rejected path must not reach the digest or transfer: {invocations:?}"
    );
}

#[test]
fn a_failed_boundary_check_is_retried_then_reported() {
    let fx = fixture(&["results"]);
    fx.runner.push_success();
    for _ in 0..2 {
        fx.runner
            .push_output(Some(255), "", "ssh: connection reset");
    }
    fx.runner.push_success();

    let report = collector_for(&fx, fast_policy(2)).run(&mockable::DefaultEnv);

    let path = single_path(&report);
    assert_path_outcome(
        path,
        &ExpectedOutcome {
            status: CollectStatus::Failed,
            attempts: 0,
            fragment: "boundary check",
        },
        "the boundary-check failure must be reported",
    );
    assert!(
        path.last_error
            .as_deref()
            .is_some_and(|reason| reason.contains("status 255")),
        "the failure status must be reported: {:?}",
        path.last_error
    );
    assert!(
        path.verification.is_none(),
        "a failed check has no verification"
    );
    assert_invocations(&fx, 4, "setup, two boundary checks and cleanup");
}

#[test]
fn a_setup_failure_still_transfers_but_marks_verification_unavailable() {
    let fx = fixture(&["results"]);
    fx.runner.push_exit_code(1);
    push_successes(&fx, 3);

    let report = collector_for(&fx, fast_policy(1)).run(&mockable::DefaultEnv);

    let path = single_path(&report);
    assert_path_outcome(
        path,
        &ExpectedOutcome {
            status: CollectStatus::Unverified,
            attempts: 1,
            fragment: "guest digest directory",
        },
        "the setup failure must be reported",
    );
    assert_invocations(
        &fx,
        4,
        "setup, boundary check, transfer and cleanup run; the digest step is skipped",
    );
}
