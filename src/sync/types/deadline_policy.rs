//! The stream policy and deadline arithmetic one bounded run applies.
//!
//! Kept apart from the runner so the policy forms and the earlier-of-two
//! deadline rule are reviewable without the spawning machinery in view.

use std::time::Instant;

/// One call's stream policy and optional caller-supplied bound.
#[derive(Clone, Copy)]
pub(super) struct RunRequest<'a> {
    /// Output forwarding and environment policy.
    pub(super) policy: RunPolicy<'a>,
    /// Caller-supplied bound; `None` keeps only the runner's own deadline.
    pub(super) deadline: Option<Instant>,
}

impl<'a> RunRequest<'a> {
    /// Forwards output with no caller-supplied bound.
    pub(super) const fn forwarding() -> Self {
        Self {
            policy: RunPolicy::forwarding(),
            deadline: None,
        }
    }

    /// Captures output with no caller-supplied bound.
    pub(super) const fn capturing() -> Self {
        Self {
            policy: RunPolicy::capturing(),
            deadline: None,
        }
    }

    /// Forwards output, removing `removed` from the child's environment.
    pub(super) const fn forwarding_without(removed: &'a [&'a str]) -> Self {
        Self {
            policy: RunPolicy::forwarding_without(removed),
            deadline: None,
        }
    }

    /// Captures output, removing `removed` from the child's environment.
    pub(super) const fn capturing_without(removed: &'a [&'a str]) -> Self {
        Self {
            policy: RunPolicy::capturing_without(removed),
            deadline: None,
        }
    }

    /// Forwards output, bounded by `deadline` as well as the runner's own.
    pub(super) const fn forwarding_until(deadline: Instant) -> Self {
        Self {
            policy: RunPolicy::forwarding(),
            deadline: Some(deadline),
        }
    }

    /// Captures output, bounded by `deadline` as well as the runner's own.
    pub(super) const fn capturing_until(deadline: Instant) -> Self {
        Self {
            policy: RunPolicy::capturing(),
            deadline: Some(deadline),
        }
    }
}

/// The stream policy and absolute deadline of one bounded run.
#[derive(Clone, Copy)]
pub(super) struct RunBound<'a> {
    /// Output forwarding and environment policy.
    pub(super) policy: RunPolicy<'a>,
    /// Absolute time by which the child must finish.
    pub(super) deadline: Instant,
}

/// The stream policy of one call, without the runner's own deadline.
#[derive(Clone, Copy)]
pub(super) struct RunPolicy<'a> {
    /// Whether to forward captured bytes to this process's streams.
    pub(super) forward: bool,
    /// Environment variables removed from the child.
    pub(super) removed_env: &'a [&'a str],
}

impl<'a> RunPolicy<'a> {
    /// Forwards output and removes nothing from the child's environment.
    pub(super) const fn forwarding() -> Self {
        Self {
            forward: true,
            removed_env: &[],
        }
    }

    /// Captures output and removes nothing from the child's environment.
    pub(super) const fn capturing() -> Self {
        Self {
            forward: false,
            removed_env: &[],
        }
    }

    /// Forwards output after removing `removed` from the child's environment.
    pub(super) const fn forwarding_without(removed: &'a [&'a str]) -> Self {
        Self {
            forward: true,
            removed_env: removed,
        }
    }

    /// Captures output after removing `removed` from the child's environment.
    pub(super) const fn capturing_without(removed: &'a [&'a str]) -> Self {
        Self {
            forward: false,
            removed_env: removed,
        }
    }
}
