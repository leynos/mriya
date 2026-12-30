//! Digest fetching and verification for one declared collection path.
//!
//! Each path gets a fresh digest command that walks from the workspace root
//! and rejects a symlink component before hashing. The listing is fetched
//! through a hidden staging directory, read back and compared with the local
//! tree after the transfer. The digest command runs under the configured
//! policy deadline; a deadline expiry is terminal for that path rather than
//! retried, so a hung digest cannot hold teardown open for repeated budgets.

use cap_std::{ambient_authority, fs_utf8::Dir};
use mockable::Env;

use super::{
    digest::{digest_command, digest_file_path, remove_staging},
    guest::GuestDigest,
    precheck,
    report::CollectionPolicy,
    spec::{CollectPath, CollectionRequest, STAGING_DIRECTORY_NAME},
    verify::{VerificationResult, list_local_files, verify_collected},
};
use crate::{
    backend::InstanceNetworking,
    sync::{CommandRunner, FetchContext, SyncError, Syncer},
};

/// What the guest digest step produced for one path.
pub(super) enum DigestListing {
    /// The digest bytes fetched from the guest, before parsing.
    Available(Vec<u8>),
    /// Why no digest was available.
    Unavailable(String),
}

/// What one digest attempt returned.
pub(super) enum DigestOutcome {
    /// A digest listing was fetched for verification.
    Available(Vec<u8>),
    /// The digest walk rejected the path because a component is a symlink.
    Rejected(String),
}

/// Why one digest attempt did not produce a listing.
enum DigestAttemptError {
    /// The attempt failed and may succeed when retried.
    Retryable(String),
    /// The guest digest command reached its deadline and must not be retried.
    TimedOut(String),
}

/// The declared path and its position in the request for one digest fetch.
pub(super) struct DigestTarget<'a> {
    /// The declared path to digest.
    pub(super) path: &'a CollectPath,
    /// Position of the path in the request, selecting its listing file.
    pub(super) index: usize,
}

/// The per-path inputs for one digest attempt.
struct DigestRequest<'a, R: CommandRunner, E: Env + ?Sized> {
    /// The per-run guest digest context.
    guest: &'a GuestDigest<'a, R>,
    /// The declared path and its position.
    target: DigestTarget<'a>,
    /// Environment supplying `HOME` for a `~/` SSH identity.
    env: &'a E,
}

/// Fetches guest digest listings for one collector's request and policy.
pub(super) struct DigestFetcher<'a, R: CommandRunner> {
    /// Syncer that owns rsync and SSH command construction.
    syncer: &'a Syncer<R>,
    /// How to reach the instance.
    networking: &'a InstanceNetworking,
    /// The validated request and prepared destination.
    request: &'a CollectionRequest,
    /// Retry and digest deadline policy.
    policy: CollectionPolicy,
}

impl<'a, R: CommandRunner> DigestFetcher<'a, R> {
    /// Builds a digest fetcher from the collector's shared references.
    pub(super) const fn new(
        syncer: &'a Syncer<R>,
        networking: &'a InstanceNetworking,
        request: &'a CollectionRequest,
        policy: CollectionPolicy,
    ) -> Self {
        Self {
            syncer,
            networking,
            request,
            policy,
        }
    }

    /// Fetches the guest digest listing for `path`, retrying up to the
    /// policy's attempt count unless the digest deadline expired.
    ///
    /// # Errors
    ///
    /// Returns the last failure reason when every attempt fails, or the
    /// deadline failure as soon as a digest command times out.
    pub(super) fn fetch<E: Env + ?Sized>(
        &self,
        guest: &GuestDigest<'_, R>,
        target: DigestTarget<'_>,
        env: &E,
    ) -> Result<DigestOutcome, String> {
        let max_attempts = self.policy.max_attempts.max(1);
        let request = DigestRequest { guest, target, env };
        let mut last_error = String::from("the digest step did not run");
        for attempt in 1..=max_attempts {
            match self.fetch_once(&request) {
                Ok(outcome) => return Ok(outcome),
                Err(DigestAttemptError::TimedOut(reason)) => return Err(reason),
                Err(DigestAttemptError::Retryable(reason)) => last_error = reason,
            }
            if attempt < max_attempts {
                std::thread::sleep(self.policy.retry_delay);
            }
        }
        Err(last_error)
    }

    /// Runs the guest digest command and fetches its listing into staging.
    fn fetch_once<E: Env + ?Sized>(
        &self,
        request: &DigestRequest<'_, R, E>,
    ) -> Result<DigestOutcome, DigestAttemptError> {
        let guest = request.guest;
        let path = request.target.path;
        let env = request.env;
        let remote_digest = digest_file_path(guest.directory(), request.target.index);
        let command = digest_command(path, &remote_digest);
        let output = guest
            .run_digest(&command, self.policy.digest_timeout, env)
            .map_err(|error| {
                let reason = format!("digest command failed: {error}");
                if matches!(error, SyncError::DeadlineExceeded { .. }) {
                    DigestAttemptError::TimedOut(format!(
                        "the guest digest command timed out after {:?}: {reason}",
                        self.policy.digest_timeout
                    ))
                } else {
                    DigestAttemptError::Retryable(reason)
                }
            })?;
        if output.exit_code == Some(precheck::SYMLINK_COMPONENT_STATUS) {
            return Ok(DigestOutcome::Rejected(precheck::rejection_reason(
                path,
                output.stderr.trim(),
            )));
        }
        if output.exit_code != Some(0) {
            let status = output
                .exit_code
                .map_or_else(|| String::from("no exit status"), |code| code.to_string());
            return Err(DigestAttemptError::Retryable(format!(
                "the guest digest command exited with status {status}: {}",
                output.stderr.trim()
            )));
        }
        self.fetch_listing(&remote_digest, env)
            .map(DigestOutcome::Available)
            .map_err(DigestAttemptError::Retryable)
    }

    /// Fetches the digest file into the staging directory and reads it back.
    ///
    /// The staging directory is removed before returning, whether the fetch
    /// succeeded or failed.
    fn fetch_listing(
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
                root_identity: None,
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
}

/// Verifies `path` in `request`'s destination against the digest listing.
pub(super) fn verify_path(
    request: &CollectionRequest,
    path: &CollectPath,
    digest: DigestListing,
) -> VerificationResult {
    let destination = request.destination();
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
            VerificationResult::unavailable(format!("verification unavailable: {reason}"), files)
        }
    }
}
