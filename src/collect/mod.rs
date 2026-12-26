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
mod driver;
mod spec;
mod verify;

#[cfg(test)]
#[path = "driver_tests.rs"]
mod driver_tests;

pub use driver::{
    CollectStatus,
    CollectionPolicy,
    CollectionReport,
    Collector,
    DEFAULT_COLLECTION_ATTEMPTS,
    DEFAULT_COLLECTION_RETRY_DELAY,
    PathReport,
    collected_file_count,
    collected_files,
};
pub use spec::{
    CollectPath,
    CollectSpecError,
    CollectionRequest,
    MANIFEST_FILE_NAME,
    STAGING_DIRECTORY_NAME,
};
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
