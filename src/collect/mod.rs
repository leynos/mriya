//! Artefact collection policy: validate requests, verify received bytes and
//! drive the reverse transfer before an instance is torn down.
//!
//! Transfer and remote command construction lives in the sync layer
//! (`Syncer::fetch`, `Syncer::fetch_absolute`, `Syncer::run_remote`). This
//! module owns the policy: which paths are legal, where their files land, how
//! a guest SHA-256 listing is compared with the received files, how many times
//! to retry, and what report the run receives. A collection failure is always
//! reported through [`CollectionReport`] and never becomes a run error.

mod compare;
mod destination;
mod digest;
mod digest_step;
mod driver;
mod guest;
mod local;
mod manifest;
mod precheck;
mod report;
mod spec;
mod spec_error;
mod verify;

#[cfg(test)]
mod driver_tests;

pub use driver::Collector;
pub use manifest::{
    MANIFEST_SCHEMA_VERSION,
    MRIYA_VERSION,
    ManifestError,
    ManifestOutcome,
    PhaseTiming,
    RunManifest,
    TeardownOutcome,
    is_timed_out,
    phase_timings,
    teardown_outcome,
    unix_millis,
    write_manifest,
};
pub use report::{
    CollectStatus,
    CollectionPolicy,
    CollectionReport,
    DEFAULT_COLLECTION_ATTEMPTS,
    DEFAULT_COLLECTION_DIGEST_TIMEOUT,
    DEFAULT_COLLECTION_RETRY_DELAY,
    PathReport,
    collected_file_count,
    collected_files,
    render_collection_summary,
};
pub use spec::{CollectPath, CollectionRequest, MANIFEST_FILE_NAME, STAGING_DIRECTORY_NAME};
pub use spec_error::CollectSpecError;
pub use verify::{
    DigestEntry,
    FileEntry,
    HASH_BUFFER_BYTES,
    VerificationResult,
    VerificationStatus,
    VerifyError,
    list_local_files,
    parse_digest_listing,
    verify_collected,
};
