//! Operator-facing rendering for domain outcomes.
//!
//! Domain modules return typed reasons, notes, and warnings. This module is
//! the adapter-side renderer that turns those values into the wording an
//! operator reads, so CLI binary names, configuration keys, environment
//! variables, and recovery commands never appear in the domain roots.

pub mod cleanup;
pub mod init;
pub mod recovery;
pub mod run;
pub mod ssh_access;
