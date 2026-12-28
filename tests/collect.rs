//! Integration tests for artefact collection primitives.
//!
//! These tests drive the reverse rsync argument builder and the collection
//! driver over a filesystem-backed command runner that stands in for the
//! guest workspace, so integrity, retries and difficult names are exercised
//! without a paid VM.

mod collect {
    //! Integration test modules for collection primitives.

    pub mod boundary;
    pub mod double;
    pub mod fetch_args;
    pub mod fixture;
    mod guest_tree;
    pub mod rsh_tokens;
    mod rsync_ops;
    pub mod transfer;
}
