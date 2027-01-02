//! Collection driver: run the digest step, transfer and verification per path.
//!
//! Each declared path is processed independently. The digest itself walks from
//! the workspace root without following symlinks and rejects any declared path
//! whose cumulative components include a symbolic link before hashing; the
//! transfer uses a root-anchored rsync source with no-follow path components,
//! so a component replaced between validation and access cannot cause a read
//! outside the workspace. The digest step runs before the transfer so a file
//! that changes between the two produces a mismatch, not a false success.
//! Digest and transfer are each retried up to a fixed number of attempts with
//! a fixed delay; rsync only transfers missing or changed files on a retry. A
//! failure for one path never stops the others and never returns an error that
//! could end the run. The digest command is bounded by
//! [`CollectionPolicy::digest_timeout`], and the per-run digest-directory
//! setup, workspace boundary check and final cleanup use the collection
//! command deadline, so a stalled command cannot hold teardown open.

use std::time::Instant;

use mockable::Env;

use super::{
    digest::elapsed_nanos,
    digest_step::{DigestFetcher, DigestListing, DigestOutcome, DigestTarget, verify_path},
    guest::GuestDigest,
    precheck,
    report::{
        CollectStatus,
        CollectionPolicy,
        CollectionReport,
        DEFAULT_COLLECTION_ATTEMPTS,
        DEFAULT_COLLECTION_DIGEST_TIMEOUT,
        DEFAULT_COLLECTION_RETRY_DELAY,
        PathReport,
    },
    spec::{CollectPath, CollectionRequest},
    verify::VerificationStatus,
};
use crate::{
    backend::InstanceNetworking,
    sync::{CommandRunner, FetchContext, Syncer},
};

/// One declared path and its position in declaration order.
struct PathTarget<'a> {
    /// Zero-based index of the path in the request.
    index: usize,
    /// The declared path to collect.
    path: &'a CollectPath,
}

/// The current path and the instant its collection began.
struct PathProgress<'a> {
    /// The declared path and its position in the request.
    target: &'a PathTarget<'a>,
    /// When collection of this path started.
    started: Instant,
}

/// The per-run state shared by every path's collection.
struct CollectionContext<'a> {
    /// Why the guest digest directory could not be created, when it could not.
    ///
    /// A setup failure skips the digest step for every path but still lets the
    /// transfer run, so the files arrive with verification marked unavailable.
    setup_error: Option<&'a str>,
}

/// Runs collection for a request against a live instance.
///
/// The collector borrows the syncer and networking so it can be constructed in
/// the run phase where both are in scope.
pub struct Collector<'a, R: CommandRunner> {
    /// Syncer that owns rsync and SSH command construction.
    syncer: &'a Syncer<R>,
    /// How to reach the instance.
    networking: &'a InstanceNetworking,
    /// The validated request and prepared destination.
    request: &'a CollectionRequest,
    /// Retry policy.
    policy: CollectionPolicy,
    /// Unique guest directory holding this run's digest listings.
    guest: GuestDigest<'a, R>,
}

impl<'a, R: CommandRunner> Collector<'a, R> {
    /// Creates a collector with the default retry policy.
    ///
    /// # Parameters
    /// - `syncer`: the configured sync adapter that builds and runs rsync and SSH commands.
    /// - `networking`: how to reach the live instance.
    /// - `request`: the validated paths and prepared local destination.
    ///
    /// # Returns
    /// A collector ready to run with [`DEFAULT_COLLECTION_ATTEMPTS`] attempts
    /// and [`DEFAULT_COLLECTION_RETRY_DELAY`]. Each collector owns a fresh
    /// guest digest directory so a listing cannot collide with a declared
    /// path.
    #[must_use]
    pub fn new(
        syncer: &'a Syncer<R>,
        networking: &'a InstanceNetworking,
        request: &'a CollectionRequest,
    ) -> Self {
        Self {
            syncer,
            networking,
            request,
            policy: CollectionPolicy {
                max_attempts: DEFAULT_COLLECTION_ATTEMPTS,
                retry_delay: DEFAULT_COLLECTION_RETRY_DELAY,
                digest_timeout: DEFAULT_COLLECTION_DIGEST_TIMEOUT,
            },
            guest: GuestDigest::new(syncer, networking),
        }
    }

    /// Returns the guest directory holding this run's digest listings.
    ///
    /// # Returns
    /// The absolute guest path created exclusively before the first digest
    /// step and removed after the collection finishes.
    #[must_use]
    pub fn guest_directory(&self) -> &str { self.guest.directory() }

    /// Overrides the retry policy.
    ///
    /// # Parameters
    /// - `policy`: the attempt budget and delay to use.
    ///
    /// # Returns
    /// The collector configured with `policy`.
    #[must_use]
    pub const fn with_policy(mut self, policy: CollectionPolicy) -> Self {
        self.policy = policy;
        self
    }

    /// Collects every declared path and returns the report.
    ///
    /// `env` supplies `HOME` for a `~/` SSH identity, exactly as the sync and
    /// remote-command paths use it.
    ///
    /// # Parameters
    /// - `env`: the environment used for identity expansion.
    ///
    /// # Returns
    /// A report with one entry per declared path, in declaration order, and
    /// the total collection duration. A collection failure is reported here
    /// and never returned as an error.
    #[must_use]
    pub fn run(&self, env: &(impl Env + ?Sized)) -> CollectionReport {
        let started = Instant::now();
        if self.request.paths().is_empty() {
            return CollectionReport {
                paths: Vec::new(),
                total_duration_nanos: elapsed_nanos(started.elapsed()),
            };
        }
        let setup = self.guest.setup(env);
        let context = CollectionContext {
            setup_error: setup.as_deref(),
        };
        let paths = self
            .request
            .paths()
            .iter()
            .enumerate()
            .map(|(index, path)| {
                let target = PathTarget { index, path };
                self.collect_one(&target, &context, env)
            })
            .collect();
        self.guest.cleanup(env);
        CollectionReport {
            paths,
            total_duration_nanos: elapsed_nanos(started.elapsed()),
        }
    }

    /// Collects one path and builds its report.
    fn collect_one(
        &self,
        target: &PathTarget<'_>,
        context: &CollectionContext<'_>,
        env: &(impl Env + ?Sized),
    ) -> PathReport {
        let progress = PathProgress {
            target,
            started: Instant::now(),
        };
        if let Err(reason) = precheck::check(&self.guest, target.path, self.policy, env) {
            return failed_report(&progress, 0, reason);
        }
        let listing = if let Some(reason) = context.setup_error {
            DigestListing::Unavailable(reason.to_owned())
        } else {
            let fetcher =
                DigestFetcher::new(self.syncer, self.networking, self.request, self.policy);
            let digest_target = DigestTarget {
                path: target.path,
                index: target.index,
            };
            match fetcher.fetch(&self.guest, digest_target, env) {
                Ok(DigestOutcome::Available(bytes)) => DigestListing::Available(bytes),
                Ok(DigestOutcome::Rejected(reason)) => {
                    return failed_report(&progress, 0, reason);
                }
                Err(reason) => DigestListing::Unavailable(reason),
            }
        };
        self.verify_after_transfer(&progress, env, listing)
    }

    /// Transfers the current path and verifies it against the digest listing.
    fn verify_after_transfer(
        &self,
        progress: &PathProgress<'_>,
        env: &(impl Env + ?Sized),
        listing: DigestListing,
    ) -> PathReport {
        let target = progress.target;
        match self.transfer_with_retries(target.path, env) {
            Err(error) => failed_report(progress, self.policy.max_attempts.max(1), error),
            Ok(attempts) => {
                let verification = verify_path(self.request, target.path, listing);
                let status = match verification.status {
                    VerificationStatus::Verified => CollectStatus::Collected,
                    VerificationStatus::Mismatch | VerificationStatus::Unavailable => {
                        CollectStatus::Unverified
                    }
                };
                let last_error = verification.reason.clone();
                PathReport {
                    path: target.path.as_str().to_owned(),
                    status,
                    attempts,
                    last_error,
                    verification: Some(verification),
                    duration_nanos: elapsed_nanos(progress.started.elapsed()),
                }
            }
        }
    }

    /// Transfers `path`, retrying up to the policy's attempt count.
    ///
    /// A zero `max_attempts` still performs one attempt, so reporting and the
    /// retry loops share the same effective floor rather than the configured
    /// zero.
    ///
    /// Returns `Ok(attempts)` on success or `Err(last_error)` after the final
    /// attempt fails.
    fn transfer_with_retries(
        &self,
        path: &CollectPath,
        env: &(impl Env + ?Sized),
    ) -> Result<u32, String> {
        let max_attempts = self.policy.max_attempts.max(1);
        let root_identity = self.guest.expected_root_identity();
        let context = FetchContext {
            networking: self.networking,
            env,
            root_identity: root_identity.as_deref(),
        };
        let mut last_error = String::new();
        for attempt in 1..=max_attempts {
            match self.syncer.fetch_with_context(
                &context,
                path.as_str(),
                self.request.destination(),
            ) {
                Ok(()) => return Ok(attempt),
                Err(error) => last_error = error.to_string(),
            }
            if attempt < max_attempts {
                std::thread::sleep(self.policy.retry_delay);
            }
        }
        Err(last_error)
    }
}

/// Builds the failed report for a path rejected or failed before verification.
fn failed_report(progress: &PathProgress<'_>, attempts: u32, reason: String) -> PathReport {
    PathReport {
        path: progress.target.path.as_str().to_owned(),
        status: CollectStatus::Failed,
        attempts,
        last_error: Some(reason),
        verification: None,
        duration_nanos: elapsed_nanos(progress.started.elapsed()),
    }
}
