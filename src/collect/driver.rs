//! Collection driver: run the digest step, transfer and verification per path.
//!
//! Each declared path is processed independently. The digest step runs before
//! the transfer so a file that changes between the two produces a mismatch,
//! not a false success. Digest and transfer are each retried up to a fixed
//! number of attempts with a fixed delay; rsync only transfers missing or
//! changed files on a retry. A failure for one path never stops the others and
//! never returns an error that could end the run.

use std::time::Instant;

use cap_std::{ambient_authority, fs_utf8::Dir};
use mockable::Env;

use super::{
    digest::{digest_command, digest_file_path, elapsed_nanos, remove_staging},
    report::{
        CollectStatus,
        CollectionPolicy,
        CollectionReport,
        DEFAULT_COLLECTION_ATTEMPTS,
        DEFAULT_COLLECTION_RETRY_DELAY,
        PathReport,
    },
    spec::{CollectPath, CollectionRequest, STAGING_DIRECTORY_NAME},
    verify::{
        FileEntry,
        VerificationResult,
        VerificationStatus,
        list_local_files,
        verify_collected,
    },
};
use crate::{
    backend::InstanceNetworking,
    sync::{CommandRunner, FetchContext, Syncer},
};

/// What the guest digest step produced for one path.
enum DigestListing {
    /// The digest bytes fetched from the guest, before parsing.
    Available(Vec<u8>),
    /// Why no digest was available.
    Unavailable(String),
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
    /// and [`DEFAULT_COLLECTION_RETRY_DELAY`].
    #[must_use]
    pub const fn new(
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
            },
        }
    }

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
        let paths = self
            .request
            .paths()
            .iter()
            .enumerate()
            .map(|(index, path)| self.collect_one(index, path, env))
            .collect();
        CollectionReport {
            paths,
            total_duration_nanos: elapsed_nanos(started.elapsed()),
        }
    }

    /// Collects one path and builds its report.
    fn collect_one(
        &self,
        index: usize,
        path: &CollectPath,
        env: &(impl Env + ?Sized),
    ) -> PathReport {
        let started = Instant::now();
        let digest = self.fetch_digest(index, path, env);
        let (status, attempts, last_error, verification) =
            match self.transfer_with_retries(path, env) {
                Err(error) => (
                    CollectStatus::Failed,
                    self.effective_attempts(),
                    Some(error),
                    None,
                ),
                Ok(attempts) => {
                    let verification = self.verify(path, digest);
                    let status = match verification.status {
                        VerificationStatus::Verified => CollectStatus::Collected,
                        VerificationStatus::Mismatch | VerificationStatus::Unavailable => {
                            CollectStatus::Unverified
                        }
                    };
                    let last_error = verification.reason.clone();
                    (status, attempts, last_error, Some(verification))
                }
            };
        PathReport {
            path: path.as_str().to_owned(),
            status,
            attempts,
            last_error,
            verification,
            duration_nanos: elapsed_nanos(started.elapsed()),
        }
    }

    /// Returns the attempt count actually used by the retry loops.
    ///
    /// A zero `max_attempts` still performs one attempt, so reporting must use
    /// the same effective floor rather than the configured zero.
    const fn effective_attempts(&self) -> u32 {
        if self.policy.max_attempts == 0 {
            1
        } else {
            self.policy.max_attempts
        }
    }

    /// Transfers `path`, retrying up to the policy's attempt count.
    ///
    /// Returns `Ok(attempts)` on success or `Err(last_error)` after the final
    /// attempt fails.
    fn transfer_with_retries(
        &self,
        path: &CollectPath,
        env: &(impl Env + ?Sized),
    ) -> Result<u32, String> {
        let max_attempts = self.effective_attempts();
        let context = FetchContext {
            networking: self.networking,
            env,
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

    /// Fetches the guest digest listing for `path`, retrying up to the
    /// policy's attempt count.
    fn fetch_digest(
        &self,
        index: usize,
        path: &CollectPath,
        env: &(impl Env + ?Sized),
    ) -> DigestListing {
        let max_attempts = self.effective_attempts();
        let mut last_error = String::from("the digest step did not run");
        for attempt in 1..=max_attempts {
            match self.fetch_digest_once(index, path, env) {
                Ok(bytes) => return DigestListing::Available(bytes),
                Err(reason) => last_error = reason,
            }
            if attempt < max_attempts {
                std::thread::sleep(self.policy.retry_delay);
            }
        }
        DigestListing::Unavailable(last_error)
    }

    /// Runs the guest digest command and fetches its listing into staging.
    fn fetch_digest_once(
        &self,
        index: usize,
        path: &CollectPath,
        env: &(impl Env + ?Sized),
    ) -> Result<Vec<u8>, String> {
        let remote_digest = digest_file_path(index);
        let command = digest_command(path, &remote_digest);
        let output = self
            .syncer
            .run_remote_with_env(self.networking, &command, env)
            .map_err(|error| format!("digest command failed: {error}"))?;
        if output.exit_code != Some(0) {
            let status = output
                .exit_code
                .map_or_else(|| String::from("no exit status"), |code| code.to_string());
            return Err(format!(
                "the guest digest command exited with status {status}: {}",
                output.stderr.trim()
            ));
        }
        self.fetch_digest_listing(&remote_digest, env)
    }

    /// Fetches the digest file into the staging directory and reads it back.
    ///
    /// The staging directory is removed before returning, whether the fetch
    /// succeeded or failed.
    fn fetch_digest_listing(
        &self,
        remote_digest: &str,
        env: &(impl Env + ?Sized),
    ) -> Result<Vec<u8>, String> {
        let destination = self.request.destination();
        let staging = self.request.staging_directory();
        let prepared = Dir::create_ambient_dir_all(&staging, ambient_authority())
            .map_err(|error| format!("cannot create the staging directory: {error}"));
        let fetched = prepared.and_then(|()| {
            let context = FetchContext {
                networking: self.networking,
                env,
            };
            self.syncer
                .fetch_absolute_with_context(&context, remote_digest, &staging)
                .map_err(|error| format!("cannot fetch the digest listing: {error}"))
        });
        let read = fetched.and_then(|()| {
            let root = Dir::open_ambient_dir(destination, ambient_authority())
                .map_err(|error| format!("cannot open the destination: {error}"))?;
            let relative = format!(
                "{STAGING_DIRECTORY_NAME}/{}",
                remote_digest.trim_start_matches('/')
            );
            root.read(relative)
                .map_err(|error| format!("cannot read the fetched digest listing: {error}"))
        });
        // The staging directory is disposable; a cleanup failure must not hide
        // the digest result or the transfer that follows.
        drop(remove_staging(destination));
        read
    }

    /// Verifies `path` against the digest produced before the transfer.
    fn verify(&self, path: &CollectPath, digest: DigestListing) -> VerificationResult {
        let destination = self.request.destination();
        match digest {
            DigestListing::Available(bytes) => {
                verify_collected(destination.as_std_path(), path.as_str(), &bytes).unwrap_or_else(
                    |error| {
                        let files = list_local_files(destination.as_std_path(), path.as_str())
                            .unwrap_or_default();
                        VerificationResult::unavailable(error.to_string(), files)
                    },
                )
            }
            DigestListing::Unavailable(reason) => {
                let files =
                    list_local_files(destination.as_std_path(), path.as_str()).unwrap_or_default();
                VerificationResult::unavailable(
                    format!("verification unavailable: {reason}"),
                    files,
                )
            }
        }
    }
}

/// Returns the total number of received files recorded in `report`.
///
/// # Parameters
/// - `report`: the collection report to inspect.
///
/// # Returns
/// The sum of the recorded file entries across all paths.
#[must_use]
pub fn collected_file_count(report: &CollectionReport) -> usize {
    report
        .paths
        .iter()
        .filter_map(|path| path.verification.as_ref())
        .map(|verification| verification.files.len())
        .sum()
}

/// Returns every received file entry recorded in `report`.
///
/// # Parameters
/// - `report`: the collection report to inspect.
///
/// # Returns
/// Borrowed entries for every recorded file, in path and listing order.
#[must_use]
pub fn collected_files(report: &CollectionReport) -> Vec<&FileEntry> {
    report
        .paths
        .iter()
        .filter_map(|path| path.verification.as_ref())
        .flat_map(|verification| verification.files.iter())
        .collect()
}
