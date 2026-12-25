//! Shared gating helpers for the opt-in live Scaleway suites.
//!
//! Both live suites skip rather than fail when `MRIYA_RUN_SCALEWAY_TESTS` is
//! unset or credentials are absent. rstest-bdd unwraps `Result` fixtures in the
//! scenario prelude, so a skip reason must travel in [`Gated`] until a step
//! calls [`Gated::ready_or_skip`].

use mockable::{DefaultEnv, Env};
use rstest_bdd::skip;

/// Reports whether the live Scaleway suite was opted into.
pub fn scaleway_integration_enabled() -> bool {
    let enabled = DefaultEnv
        .raw("MRIYA_RUN_SCALEWAY_TESTS")
        .unwrap_or_default();
    matches!(
        enabled.trim().to_ascii_lowercase().as_str(),
        "1" | "true" | "yes"
    )
}

/// A live-test dependency that is either ready or unavailable for a reason.
///
/// rstest-bdd 0.6 unwraps `Result` fixtures in the scenario prelude, so an
/// `Err` would fail the scenario before any step could call `skip!`. Live
/// dependencies that are merely switched off therefore travel in this wrapper
/// and the steps decide whether to skip.
#[derive(Clone)]
pub enum Gated<T> {
    /// The dependency is ready for the scenario.
    Ready(T),
    /// The scenario must skip for the recorded reason.
    Unavailable(String),
}

impl<T> Gated<T> {
    /// Returns the dependency, or skips the running scenario with the reason.
    pub fn ready_or_skip(self) -> T {
        match self {
            Self::Ready(value) => value,
            Self::Unavailable(reason) => skip!("{}", reason),
        }
    }
}

impl<T> From<Result<T, String>> for Gated<T> {
    fn from(result: Result<T, String>) -> Self {
        result.map_or_else(Self::Unavailable, Self::Ready)
    }
}
