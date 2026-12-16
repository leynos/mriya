//! Live verification that ownership-aware cleanup leaves no residue.
//!
//! Each scenario inventories servers, Instance volumes, Block Storage volumes,
//! and public IPs before and after it runs, then requires the project to be
//! back to its starting state. The suite only runs with
//! `MRIYA_RUN_SCALEWAY_TESTS=1`, against a dedicated project, because it
//! creates and deletes billable resources.
//!
//! These are plain `#[test]` functions, not `rstest-bdd` steps. Without the
//! opt-in a scenario prints why it did not run and returns, so a host with no
//! cloud access never fails the suite. Once the opt-in is present, a missing
//! credential, unreadable configuration, or unusable backend fails the suite:
//! an opted-in host that cannot verify teardown must say so rather than
//! silently pass.
//!
//! The suite is split below the module-size budget: [`support`] owns the live
//! setup and error classification, [`scenarios`] the cleanup runs, and
//! [`cache`] the cache-marker lifecycle. Every scenario compares project-wide
//! inventory, so they must never run concurrently; see [`support::live_guard`]
//! and the `live-scaleway-cleanup` nextest test group in `.config/nextest.toml`.

/// Reports why a live scenario did not run and returns from the test.
macro_rules! skip_live {
    ($($arg:tt)*) => {{
        use std::io::Write as _;
        writeln!(std::io::stderr(), "skipping live scenario: {}", format_args!($($arg)*)).ok();
        return;
    }};
}

/// Unwraps a setup result, skipping only when the suite was not opted into.
///
/// With the opt-in present, a setup failure means the live scenario cannot be
/// verified at all, so it must fail the suite rather than pass silently.
macro_rules! require_live {
    ($expr:expr) => {
        match $expr {
            Ok(value) => value,
            Err(reason) => {
                // With the opt-in present, a setup failure is a test failure.
                assert!(
                    !$crate::support::enabled(),
                    "live scenario setup failed: {reason}"
                );
                skip_live!("{}", reason);
            }
        }
    };
}

/// Unwraps cache setup, enforcing a failure and skipping a permitted skip.
macro_rules! require_cache_live {
    ($expr:expr) => {
        match $expr {
            Ok(value) => value,
            Err(outcome) => {
                outcome.enforce("cache setup");
                return;
            }
        }
    };
}

#[path = "scaleway_cleanup/support.rs"]
mod support;

#[cfg(test)]
#[path = "scaleway_cleanup/support_tests.rs"]
mod support_tests;

#[path = "scaleway_cleanup/scenarios.rs"]
mod scenarios;

#[path = "scaleway_cleanup/cache.rs"]
mod cache;
