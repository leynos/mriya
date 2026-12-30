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
    mod fetch_lists;
    mod fetch_support;
    pub mod fixture;
    mod guard_transport;
    mod guest_command;
    mod guest_tree;
    mod live_digest;
    mod live_digest_support;
    mod race;
    mod race_hook;
    pub mod rsh_tokens;
    mod rsync_copy;
    mod rsync_ops;
    pub mod transfer;
}
