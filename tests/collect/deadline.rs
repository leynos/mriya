//! Collection deadline tests over the filesystem double.
//!
//! These tests exercise the guest digest deadline policy: a healthy digest
//! that exceeds a short deadline is reported as unavailable while the transfer
//! still runs, and raising the deadline lets the same digest verify.

use std::time::Duration;

use mriya::collect::{CollectStatus, CollectionPolicy, VerificationStatus};

use super::fixture::scenario;

/// A digest that exceeds a short explicit policy deadline is reported as
/// unavailable while the transfer still runs; raising the policy deadline
/// lets the same healthy digest verify.
///
/// This test uses an explicitly configured deadline with a short delay to keep
/// the failure and success cases fast; the default 30-minute deadline is
/// covered by the larger synthetic delay test in `transfer.rs`.
#[test]
fn the_configured_digest_deadline_can_be_raised_for_a_healthy_digest() {
    let short_scenario = scenario(&["results"]).expect("scenario builds");
    short_scenario
        .runner
        .write_file("results/shared.bin", b"payload")
        .expect("guest file writes");
    short_scenario
        .runner
        .delay_digest(Duration::from_millis(800));
    let policy = CollectionPolicy {
        max_attempts: 1,
        retry_delay: Duration::ZERO,
        digest_timeout: Duration::from_millis(300),
    };
    let short = short_scenario.collect_with_policy(policy);
    let short_path = short.paths.first().expect("one path");
    assert_eq!(
        short_path.status,
        CollectStatus::Unverified,
        "{short_path:?}"
    );
    assert_eq!(short_path.attempts, 1);
    assert_eq!(
        short_scenario
            .read_destination("results/shared.bin")
            .expect("file reads"),
        b"payload",
        "the transfer must still run after a digest timeout"
    );

    let raised_scenario = scenario(&["results"]).expect("scenario builds");
    raised_scenario
        .runner
        .write_file("results/shared.bin", b"payload")
        .expect("guest file writes");
    raised_scenario
        .runner
        .delay_digest(Duration::from_millis(800));
    let raised = raised_scenario.collect_with_policy(CollectionPolicy {
        max_attempts: 1,
        retry_delay: Duration::ZERO,
        digest_timeout: Duration::from_secs(30),
    });
    let raised_path = raised.paths.first().expect("one path");
    assert_eq!(
        raised_path.status,
        CollectStatus::Collected,
        "{raised_path:?}"
    );
    assert_eq!(
        raised_path.verification.as_ref().map(|v| v.status),
        Some(VerificationStatus::Verified)
    );
}
