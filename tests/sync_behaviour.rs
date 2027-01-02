//! Sync behaviour integration test suite.
//!
//! This integration-test entry point wires the shared fixtures and the
//! `tests/sync/` modules together. It exercises the sync adapter, including
//! real-rsync argument and transport regressions, through the public API.

#[path = "common/operand_source.rs"]
mod operand_source;

mod sync;
